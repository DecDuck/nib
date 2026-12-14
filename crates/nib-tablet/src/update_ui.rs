//! Settings > About's software update: drives the `Update` global. Opening
//! the pane asks the server what build it has (`GET /updates/tablet`); when
//! it isn't this one, Install downloads and installs it (`update.rs`, on a
//! thread of its own) and nib restarts into it.
//!
//! The text changes only when the state does (checking, available,
//! installing, restarting), so a check costs a refresh or two, and an
//! install shows no progress that would repaint the row while it downloads.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use nib_client::types::TabletUpdate;
use slint::{ComponentHandle as _, Global as _};

use crate::app::{AppWindow, Update as UpdateGlobal};
use crate::calls::{Cloud, Fail};
use crate::update::{self, Wanted};

/// How often a running install is looked in on.
const TICK: Duration = Duration::from_millis(250);
/// How long "Restarting" shows before nib exits: long enough to be on the glass.
const SHOW_RESTART: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum State {
    Idle,
    Checking,
    Current,
    Available(Wanted),
    /// The server has no build (or is older than updates).
    NoBuild,
    SignedOut,
    Unreachable,
    Installing(Wanted),
    Restarting,
    Failed(String),
}

impl State {
    fn busy(&self) -> bool {
        matches!(self, State::Checking | State::Installing(_) | State::Restarting)
    }
}

/// What the row says about `state`, and its button.
pub(crate) fn text(state: &State) -> (String, &'static str) {
    match state {
        State::Idle => (String::new(), "Check"),
        State::Checking => ("Asking the server…".into(), ""),
        State::Current => ("Up to date".into(), "Check"),
        State::Available(u) => (format!("{} is available · {}", u.version, update::size(u.size)), "Install"),
        State::NoBuild => ("The server has no build to install".into(), "Check"),
        State::SignedOut => ("Sign in under Sync & account to get updates".into(), ""),
        State::Unreachable => ("Can't reach the server".into(), "Check"),
        State::Installing(w) => (format!("Installing {}…", w.version), ""),
        State::Restarting => ("Installed. Restarting…".into(), ""),
        State::Failed(why) => (format!("Didn't install: {why}"), "Check"),
    }
}

/// What the server's answer means here.
fn checked(result: Result<TabletUpdate, Fail>) -> State {
    match result {
        Ok(u) if Some(u.version.as_str()) == update::BUILD => State::Current,
        Ok(u) => State::Available(u.into()),
        Err(Fail::NotFound) => State::NoBuild,
        Err(Fail::SignedOut) => State::SignedOut,
        Err(Fail::Unreachable(_)) => State::Unreachable,
        Err(Fail::Server(why)) => State::Failed(why),
    }
}

pub(crate) fn show(ui: &AppWindow, state: &State) {
    let g = UpdateGlobal::get(ui);
    let (detail, action) = text(state);
    if g.get_detail() != detail.as_str() {
        g.set_detail(detail.into());
    }
    if g.get_action() != action {
        g.set_action(action.into());
    }
}

struct Ui {
    state: State,
    running: Option<Receiver<Result<(), String>>>,
    /// Looks in on a running install.
    timer: slint::Timer,
}

/// Hook the `Update` global up. `restart` is set once an update is in place:
/// the event loop then saves everything and exits with `update::RESTART`.
pub fn attach(ui: &AppWindow, cloud: Rc<Cloud>, restart: Rc<Cell<bool>>) {
    let g = UpdateGlobal::get(ui);
    g.set_installed(update::BUILD.unwrap_or("Development build").into());
    // Kept alive by the callbacks below, as long as the window.
    let s = Rc::new(RefCell::new(Ui { state: State::Idle, running: None, timer: slint::Timer::default() }));
    show(ui, &State::Idle);

    let set = {
        let ui = ui.as_weak();
        let s = s.clone();
        move |state: State| {
            if let Some(ui) = ui.upgrade() {
                show(&ui, &state);
            }
            s.borrow_mut().state = state;
        }
    };

    let check = {
        let (cloud, s, set) = (cloud.clone(), s.clone(), set.clone());
        move || {
            if s.borrow().state.busy() {
                return;
            }
            if !cloud.signed_in() {
                return set(State::SignedOut);
            }
            set(State::Checking);
            let set = set.clone();
            cloud.call(
                |client| async move { client.tablet_update().send().await.map(|r| r.into_inner()).map_err(Fail::from) },
                move |result| set(checked(result)),
            );
        }
    };
    g.on_check(check.clone());

    g.on_act({
        let s = s.clone();
        let set = set.clone();
        move || {
            // Cloned: `check` and `set` borrow the state again.
            let state = s.borrow().state.clone();
            let wanted = match state {
                State::Available(u) => u,
                State::Installing(_) | State::Restarting | State::Checking => return,
                _ => return check(),
            };
            if cfg!(not(feature = "device")) {
                return set(State::Failed("the simulator doesn't install builds".into()));
            }
            let (server, token) = cloud.account();
            let (tx, rx) = mpsc::channel();
            let job = wanted.clone();
            let started = std::thread::Builder::new().name("nib-update".into()).spawn(move || {
                let result = update::install_dir()
                    .map_err(|e| format!("can't find nib's folder: {e}"))
                    .and_then(|dir| update::download_and_install(&server, &token, &job, &dir));
                let _ = tx.send(result);
            });
            if let Err(e) = started {
                return set(State::Failed(e.to_string()));
            }
            eprintln!("nib-tablet: installing build {}", wanted.version);
            s.borrow_mut().running = Some(rx);
            set(State::Installing(wanted));
            let weak = Rc::downgrade(&s);
            let (set, restart) = (set.clone(), restart.clone());
            s.borrow().timer.start(slint::TimerMode::Repeated, TICK, move || {
                let Some(s) = weak.upgrade() else { return };
                let polled = s.borrow().running.as_ref().map(|rx| rx.try_recv());
                let result = match polled {
                    Some(Ok(result)) => result,
                    Some(Err(TryRecvError::Empty)) => return,
                    Some(Err(TryRecvError::Disconnected)) => Err("the install stopped".into()),
                    None => return,
                };
                s.borrow_mut().running = None;
                s.borrow().timer.stop();
                match result {
                    Ok(()) => {
                        eprintln!("nib-tablet: update installed; restarting");
                        set(State::Restarting);
                        let restart = restart.clone();
                        slint::Timer::single_shot(SHOW_RESTART, move || restart.set(true));
                    }
                    Err(why) => {
                        eprintln!("nib-tablet: update failed: {why}");
                        set(State::Failed(why));
                    }
                }
            });
        }
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn build(version: &str) -> TabletUpdate {
        serde_json::from_value(serde_json::json!({
            "version": version, "sha256": "ab".repeat(32), "size": 14_900_000, "published_at": "2026-12-14T01:30:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn another_build_is_offered() {
        assert_eq!(text(&checked(Ok(build("0e55c4a 2026-12-14 01:30")))).1, "Install");
        assert_eq!(text(&checked(Ok(build("0e55c4a 2026-12-14 01:30")))).0, "0e55c4a 2026-12-14 01:30 is available · 14.2 MB");
        assert_eq!(checked(Err(Fail::NotFound)), State::NoBuild);
        assert_eq!(checked(Err(Fail::Unreachable("down".into()))), State::Unreachable);
        assert_eq!(text(&State::Installing(build("x").into())).1, "", "no button while busy");
    }
}
