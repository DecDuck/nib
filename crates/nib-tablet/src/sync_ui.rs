//! Sync in the shell: keeps the library in step with the nib server the
//! tablet is signed in to (`nib-sync`, on a thread of its own), over the
//! live connection, and says where it is at in Settings > Sync & account.
//!
//! - Settings > Sync & account starts and stops it with the account
//!   ([`SyncUi::set_account`]); a refused token signs the tablet out there.
//! - The event loop holds the files the shown app has open
//!   ([`SyncUi::hold`]): sync doesn't write them until they're let go, which
//!   pokes it. It pokes after file management too.
//! - What sync changed refills the file lists (one refresh), and goes to the
//!   apps ([`SyncUi::take_changed`]), so none keeps a stale copy loaded.
//! - A file deleted on another device goes to the Trash here, not away.
//!
//! The status line changes only when sync's state does: "Syncing…" with no
//! count, so a pass costs at most two refreshes of the pane, and none when
//! it isn't showing.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use nib_sync::{Config, Event, Handle, Held, Status};
use slint::{ComponentHandle as _, Global as _};

use crate::app::{Account as AccountUi, AppWindow};
use crate::clock;
use crate::cloud::{self, Account};
use crate::library_ui::LibraryUi;
use crate::store::Library;

/// How often sync's news is picked up.
const TICK: Duration = Duration::from_millis(250);

pub struct SyncUi {
    root: PathBuf,
    device_name: &'static str,
    held: Held,
    /// The account it runs as (server, token), and the running sync.
    running: RefCell<Option<((String, String), Handle)>>,
    refused: Cell<bool>,
    changed: RefCell<Vec<String>>,
    status: RefCell<String>,
    timer: slint::Timer,
}

impl SyncUi {
    /// Run as `account` (stopping when signed out, restarting for another).
    pub fn set_account(&self, account: &Account) {
        let key = (account.server.clone(), account.token.clone());
        let mut running = self.running.borrow_mut();
        let same = running.as_ref().is_some_and(|(k, _)| *k == key);
        if same && account.signed_in() {
            return;
        }
        // Dropping the handle stops it.
        *running = None;
        if !account.signed_in() {
            self.status.replace(String::new());
            return;
        }
        match self.start(account) {
            Ok(handle) => *running = Some((key, handle)),
            Err(e) => eprintln!("nib-tablet: sync can't start: {e}"),
        }
    }

    fn start(&self, account: &Account) -> Result<Handle, String> {
        let http = cloud::http(&account.token, None)?;
        // Deleted elsewhere: into the Trash here, with its sidecar.
        let trash = Library::open(self.root.clone()).map_err(|e| e.to_string())?;
        let cfg = Config {
            api: cloud::api(&account.server),
            http,
            root: self.root.clone(),
            held: self.held.clone(),
            remove: Box::new(move |_, path| trash.trash(path)),
            device_name: self.device_name.to_string(),
        };
        Ok(nib_sync::start_thread(cfg))
    }

    /// True once after the server refused the token.
    pub fn take_refused(&self) -> bool {
        self.refused.replace(false)
    }

    /// The library may have changed: sync now.
    pub fn poke(&self) {
        if let Some((_, h)) = &*self.running.borrow() {
            h.poke();
        }
    }

    /// The files the shown app has open. Letting one go pokes sync, so
    /// what waited for it is applied.
    pub fn hold(&self, paths: &[String]) {
        let mut held = self.held.lock().unwrap();
        if held.len() == paths.len() && paths.iter().all(|p| held.contains(p)) {
            return;
        }
        let let_go = held.iter().any(|p| !paths.contains(p));
        *held = paths.iter().cloned().collect::<BTreeSet<_>>();
        drop(held);
        if let_go {
            self.poke();
        }
    }

    /// Stop showing sync's news (the screenshots stage the status line).
    #[cfg(test)]
    pub fn stop_ticking(&self) {
        self.timer.stop();
    }

    /// Library paths sync wrote or removed since the last call.
    pub fn take_changed(&self) -> Vec<String> {
        std::mem::take(&mut self.changed.borrow_mut())
    }

    fn tick(&self, ui: &AppWindow, library: &LibraryUi) {
        let mut refill = false;
        loop {
            let event = match &mut *self.running.borrow_mut() {
                Some((_, h)) => h.try_event(),
                None => None,
            };
            let Some(event) = event else { break };
            match event {
                Event::Status(s) => {
                    self.status.replace(describe(&s));
                }
                Event::Changed(paths) => {
                    self.changed.borrow_mut().extend(paths);
                    refill = true;
                }
                Event::SignedOut => {
                    self.refused.set(true);
                    *self.running.borrow_mut() = None;
                }
                // Nothing uses them yet.
                Event::Message { .. } => {}
            }
        }
        if refill {
            library.refresh(ui);
        }
        let a = AccountUi::get(ui);
        let status = self.status.borrow();
        if a.get_sync() != status.as_str() {
            a.set_sync(status.as_str().into());
        }
    }
}

/// The status line.
fn describe(s: &Status) -> String {
    match s {
        Status::Connecting => "Connecting…".into(),
        Status::Syncing(_) => "Syncing…".into(),
        Status::Synced { failed: 0, .. } => "Up to date".into(),
        // Tried again on every pass.
        Status::Synced { failed: 1, .. } => "Up to date · 1 file couldn't sync".into(),
        Status::Synced { failed, .. } => format!("Up to date · {failed} files couldn't sync"),
        // Changes sync when it is back.
        Status::Offline { last: Some(t) } => format!("Offline · last synced {}", clock::describe(*t)),
        Status::Offline { last: None } => "Offline · waiting for the server".into(),
    }
}

/// Start picking up sync's news. `root` is the library's folder;
/// `device_name` names this tablet's copies when an edit conflicts.
pub fn attach(ui: &AppWindow, library: Rc<LibraryUi>, root: PathBuf, device_name: &'static str) -> Rc<SyncUi> {
    let sync = Rc::new(SyncUi {
        root,
        device_name,
        held: Held::default(),
        running: RefCell::new(None),
        refused: Cell::new(false),
        changed: RefCell::new(Vec::new()),
        status: RefCell::new(String::new()),
        timer: slint::Timer::default(),
    });
    let (weak, me) = (ui.as_weak(), Rc::downgrade(&sync));
    sync.timer.start(slint::TimerMode::Repeated, TICK, move || {
        if let (Some(ui), Some(sync)) = (weak.upgrade(), me.upgrade()) {
            sync.tick(&ui, &library);
        }
    });
    sync
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_line_doesnt_count() {
        assert_eq!(describe(&Status::Syncing(3)), describe(&Status::Syncing(2)), "no repaint per file");
        assert_eq!(describe(&Status::Synced { at: std::time::SystemTime::now(), failed: 0 }), "Up to date");
    }
}
