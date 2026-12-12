//! The account in the UI: drives the `Account` global from the account file
//! and the network thread (`cloud.rs`), and handles its callbacks.
//!
//! Signing in is the device flow: ask the server for a code, show it (with a
//! QR code of the address that has it filled in), poll until the person
//! confirms it on their phone or computer. Properties are written only when
//! they change, and nothing counts down on screen, so waiting costs no panel
//! refresh.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use nib_client::types::DeviceStatus;
use slint::{ComponentHandle as _, Global as _, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel};

use crate::app::{Account as AccountUi, AppWindow, Page};
use crate::calls::Cloud;
use crate::cloud::{self, Account, Fail, Job, Outcome, Request, Worker};
use crate::discover;

/// How often finished requests are picked up.
const TICK: Duration = Duration::from_millis(500);
/// Settings > Sync & account.
const PANE: i32 = 7;
/// The device's name in the server's list of devices.
const LABEL: &str = if cfg!(feature = "device") { "Paper Pro" } else { "nib simulator" };
/// The QR code's size on the panel, at most, in panel pixels.
const QR_PIXELS: usize = 400;

enum Phase {
    SignedOut,
    /// Asked for a code; none yet.
    Waiting,
    /// Showing a code until it is confirmed or expires.
    Code { device_code: String, expires: Instant, next_poll: Instant, interval: Duration },
    SignedIn,
}

struct State {
    path: PathBuf,
    account: Account,
    worker: Worker,
    /// Apps' calls, which go as this account.
    cloud: Rc<Cloud>,
    phase: Phase,
    /// Jobs sent and not answered yet.
    busy: usize,
    offline: bool,
    message: String,
    pane_open: bool,
    /// Servers found on the network (mDNS), while signed out.
    found: Vec<String>,
    /// The look for them in progress.
    looking: Option<Receiver<String>>,
    /// What `Account.found` shows (it is set only when this changes).
    shown_found: RefCell<Vec<String>>,
}

impl State {
    fn send(&mut self, request: Request) {
        self.busy += 1;
        self.worker.send(Job { server: self.account.server.clone(), token: self.account.token.clone(), request });
    }

    fn save(&self) {
        if let Err(e) = self.account.save(&self.path) {
            eprintln!("nib-tablet: saving the account failed: {e}");
        }
    }

    fn signed_out(&mut self, message: impl Into<String>) {
        self.phase = Phase::SignedOut;
        self.message = message.into();
        self.offline = false;
    }

    fn start_sign_in(&mut self) {
        self.phase = Phase::Waiting;
        self.message.clear();
        self.send(Request::Start { label: LABEL.into() });
    }

    /// The account file changed under us (an install script ran): use it.
    fn reload(&mut self) {
        let on_disk = Account::load(&self.path);
        if on_disk != self.account && on_disk.signed_in() {
            self.account = on_disk;
            self.phase = Phase::SignedIn;
            self.message.clear();
            self.send(Request::Me);
        }
    }

    fn unreachable(&self, fail: &Fail) -> String {
        let server = cloud::display_server(&self.account.server);
        match fail {
            Fail::Unreachable(_) => format!("Couldn't reach {server}. Check the address, and that Wi-Fi is on."),
            Fail::Server(why) => format!("{server}: {why}."),
            Fail::NotFound => format!("{server} doesn't know this request: is it a nib server?"),
            Fail::SignedOut => "This tablet was signed out.".into(),
        }
    }
}

/// Apply a finished request. Returns a QR code to show, when a code arrived.
fn handle(s: &mut State, outcome: Outcome, ui: &AppWindow) {
    s.busy = s.busy.saturating_sub(1);
    match outcome {
        Outcome::Me(result) => {
            if !matches!(s.phase, Phase::SignedIn) {
                return;
            }
            match result {
                Ok(user) => {
                    s.offline = false;
                    if (s.account.name.as_str(), s.account.email.as_str()) != (user.name.as_str(), user.email.as_str()) {
                        s.account.name = user.name;
                        s.account.email = user.email;
                        s.save();
                    }
                }
                Err(Fail::SignedOut) => {
                    s.account.token.clear();
                    s.save();
                    s.signed_out("This tablet was signed out from the server. Sign in again to use it.");
                }
                Err(e) => {
                    eprintln!("nib-tablet: account check failed: {e:?}");
                    s.offline = true;
                }
            }
        }
        Outcome::Code(result) => {
            if !matches!(s.phase, Phase::Waiting) {
                return; // Cancelled meanwhile.
            }
            match result {
                Ok(code) => {
                    let now = Instant::now();
                    let secs = |n: i64| Duration::from_secs(n.max(1).unsigned_abs());
                    let interval = secs(code.interval);
                    s.phase = Phase::Code {
                        device_code: code.device_code,
                        expires: now + secs(code.expires_in),
                        next_poll: now + interval,
                        interval,
                    };
                    let a = AccountUi::get(ui);
                    a.set_code(code.user_code.into());
                    a.set_link(cloud::display_server(&code.verification_uri).into());
                    if let Some((image, side)) = qr_image(&code.verification_uri_complete) {
                        a.set_qr(image);
                        a.set_qr_size(side as f32 / crate::platform::SCALE_FACTOR);
                    }
                }
                Err(e) => {
                    let message = s.unreachable(&e);
                    s.signed_out(message);
                }
            }
        }
        Outcome::Polled(result) => {
            let Phase::Code { next_poll, interval, .. } = &mut s.phase else { return };
            *next_poll = Instant::now() + *interval;
            match result {
                Ok(r) => match r.status {
                    DeviceStatus::Pending => {}
                    DeviceStatus::Approved => {
                        let (Some(token), Some(user)) = (r.token, r.user) else { return };
                        s.account.token = token;
                        s.account.name = user.name;
                        s.account.email = user.email;
                        s.save();
                        s.phase = Phase::SignedIn;
                        s.offline = false;
                        s.message.clear();
                    }
                    DeviceStatus::Expired => s.signed_out("The code expired. Sign in again for a new one."),
                },
                Err(Fail::NotFound) => s.signed_out("That code is no longer valid. Sign in again for a new one."),
                // Keep trying until the code expires: Wi-Fi may come back.
                Err(e) => eprintln!("nib-tablet: polling the sign-in failed: {e:?}"),
            }
        }
        Outcome::SignedOut => {}
    }
}

/// Push the state into `Account`, writing only what changed.
fn show(ui: &AppWindow, s: &State) {
    s.cloud.set_account(&s.account);
    let a = AccountUi::get(ui);
    let found = offered(s);
    if found != *s.shown_found.borrow() {
        let shown: Vec<SharedString> = found.iter().map(|u| cloud::display_server(u).into()).collect();
        a.set_found(ModelRc::from(Rc::new(VecModel::from(shown))));
        *s.shown_found.borrow_mut() = found;
    }
    let state = match s.phase {
        Phase::SignedOut => "signed-out",
        Phase::Waiting => "waiting",
        Phase::Code { .. } => "code",
        Phase::SignedIn => "signed-in",
    };
    let server = cloud::display_server(&s.account.server);
    if a.get_state() != state {
        a.set_state(state.into());
    }
    if a.get_server() != server {
        a.set_server(server.into());
    }
    if a.get_name() != s.account.name.as_str() {
        a.set_name(s.account.name.as_str().into());
    }
    if a.get_email() != s.account.email.as_str() {
        a.set_email(s.account.email.as_str().into());
    }
    if a.get_offline() != s.offline {
        a.set_offline(s.offline);
    }
    if a.get_message() != s.message.as_str() {
        a.set_message(s.message.as_str().into());
    }
}

/// The servers found that are worth offering: not the one already set, and
/// only while signed out.
fn offered(s: &State) -> Vec<String> {
    match s.phase {
        Phase::SignedOut => s.found.iter().filter(|u| **u != s.account.server).cloned().collect(),
        _ => Vec::new(),
    }
}

/// The QR code as an image, at whole panel pixels per module so it stays
/// sharp. (image, side in panel pixels)
pub(crate) fn qr_image(text: &str) -> Option<(Image, usize)> {
    // Size once to learn the module count, then at the largest whole scale.
    let (_, side) = cloud::qr(text, 1)?;
    let (dark, side) = cloud::qr(text, (QR_PIXELS / side).max(1))?;
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(side as u32, side as u32);
    for (px, d) in buf.make_mut_slice().iter_mut().zip(dark) {
        let v = if d { 0 } else { 255 };
        *px = Rgb8Pixel { r: v, g: v, b: v };
    }
    Some((Image::from_rgb8(buf), side))
}

/// The server as it should appear in the dialog: just the name when typing
/// just the name gives the same address back.
fn editable(server: &str) -> String {
    let short = cloud::display_server(server);
    match cloud::normalize_server(short) {
        Some(s) if s == server => short.to_string(),
        _ => server.to_string(),
    }
}

/// Hook up `Account` and start the tick. `path` is the account file, which
/// `cloud` was started with. Keep the returned timer alive.
pub fn attach(ui: &AppWindow, path: PathBuf, cloud: Rc<Cloud>) -> slint::Timer {
    let account = Account::load(&path);
    let signed_in = account.signed_in();
    let state = Rc::new(RefCell::new(State {
        path,
        account,
        worker: Worker::start(),
        cloud,
        phase: if signed_in { Phase::SignedIn } else { Phase::SignedOut },
        busy: 0,
        offline: false,
        message: String::new(),
        pane_open: false,
        found: Vec::new(),
        looking: None,
        shown_found: RefCell::default(),
    }));
    if signed_in {
        state.borrow_mut().send(Request::Me);
    }
    show(ui, &state.borrow());
    let a = AccountUi::get(ui);

    let (weak, st) = (ui.as_weak(), state.clone());
    a.on_edit_server(move || {
        let Some(ui) = weak.upgrade() else { return };
        let a = AccountUi::get(&ui);
        a.set_server_text(editable(&st.borrow().account.server).into());
        a.set_edit_open(true);
    });

    let weak = ui.as_weak();
    a.on_key(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        let a = AccountUi::get(&ui);
        let mut text = a.get_server_text().to_string();
        if key == "back" {
            text.pop();
        } else {
            text.push_str(&key);
        }
        a.set_server_text(text.into());
    });

    let (weak, st) = (ui.as_weak(), state.clone());
    a.on_save_server(move || {
        let Some(ui) = weak.upgrade() else { return };
        let a = AccountUi::get(&ui);
        // Nothing usable typed: the dialog stays open.
        let Some(server) = cloud::normalize_server(&a.get_server_text()) else { return };
        a.set_edit_open(false);
        let mut s = st.borrow_mut();
        s.account.server = server;
        s.save();
        s.start_sign_in();
        show(&ui, &s);
    });

    let (weak, st) = (ui.as_weak(), state.clone());
    a.on_use_found(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        let Some(server) = offered(&s).get(i as usize).cloned() else { return };
        s.account.server = server;
        s.save();
        s.start_sign_in();
        show(&ui, &s);
    });

    let (weak, st) = (ui.as_weak(), state.clone());
    a.on_sign_in(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        s.start_sign_in();
        show(&ui, &s);
    });

    let (weak, st) = (ui.as_weak(), state.clone());
    a.on_cancel(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        s.signed_out("");
        show(&ui, &s);
    });

    let (weak, st) = (ui.as_weak(), state.clone());
    a.on_sign_out(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        s.send(Request::SignOut);
        let server = std::mem::take(&mut s.account.server);
        s.account = cloud::Account { server, ..Default::default() };
        s.save();
        s.signed_out("");
        show(&ui, &s);
    });

    let timer = slint::Timer::default();
    let weak = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, TICK, move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = state.borrow_mut();
        while let Some(outcome) = s.worker.try_recv() {
            handle(&mut s, outcome, &ui);
        }
        // An app's call was refused: the server no longer knows this tablet.
        if s.cloud.take_refused() && matches!(s.phase, Phase::SignedIn) {
            s.account.token.clear();
            s.save();
            s.signed_out("This tablet was signed out from the server. Sign in again to use it.");
        }
        let now = Instant::now();
        if let Phase::Code { device_code, expires, next_poll, .. } = &s.phase {
            if now >= *expires {
                s.signed_out("The code expired. Sign in again for a new one.");
            } else if now >= *next_poll && s.busy == 0 {
                let device_code = device_code.clone();
                s.send(Request::Poll { device_code });
            }
        }
        // Opening the pane re-checks: the account file may have been written
        // (an install script), or the device signed out from the web.
        let visible = ui.get_page() == Page::Settings && ui.get_settings_section() == PANE;
        if visible && !s.pane_open {
            if matches!(s.phase, Phase::SignedOut) && s.looking.is_none() {
                s.looking = Some(discover::look());
            }
            if s.busy == 0 {
                match s.phase {
                    Phase::SignedOut => s.reload(),
                    Phase::SignedIn => s.send(Request::Me),
                    _ => {}
                }
            }
        }
        s.pane_open = visible;
        loop {
            let Some(rx) = &s.looking else { break };
            match rx.try_recv() {
                Ok(url) => {
                    if !s.found.contains(&url) {
                        s.found.push(url);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => s.looking = None,
            }
        }
        show(&ui, &s);
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dialog_shows_the_short_name_when_it_is_enough() {
        assert_eq!(editable("https://nib.example.com"), "nib.example.com");
        assert_eq!(editable("http://192.168.1.20:3001"), "192.168.1.20:3001");
        // http on a public name can't be typed as just the name.
        assert_eq!(editable("http://nib.example.com"), "http://nib.example.com");
        assert_eq!(editable(""), "");
    }

    #[test]
    fn qr_images_use_whole_pixels_per_module() {
        let (_, side) = qr_image("https://nib.example.com/link?code=BCDF-GHJK").unwrap();
        let (_, modules) = cloud::qr("https://nib.example.com/link?code=BCDF-GHJK", 1).unwrap();
        assert_eq!(side % modules, 0);
        assert!(side <= QR_PIXELS && side > QR_PIXELS / 2);
    }
}
