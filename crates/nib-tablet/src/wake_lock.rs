//! The passcode after sleep: waking shows the passcode screen over
//! everything (`LockUi`), until the device passcode is typed. Without one set,
//! waking goes straight back to where it was.
//!
//! The key store checks it (`nib_system::Passcode::login`, as at boot and as
//! xochitl's lock screen does), so wrong ones count against the same tries.
//! That takes a moment, so it runs on a thread of its own and "Checking…" is
//! drawn meanwhile. The digits stay here, never in Slint (a dot per digit),
//! and go once checked.
//!
//! While locked the event loop sends no pen to the apps and opens no
//! quick-actions dropdown; the power key still puts it to sleep, and a long
//! press quits to xochitl (which is the way out when the tries run out: it
//! asks for the PUK).

use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use slint::{ComponentHandle as _, Global as _};

use nib_system::{Attempts, Checked};

use crate::app::{AppWindow, LockUi};
use crate::passcode_ui::SharedPasscode;

const POLL: Duration = Duration::from_millis(100);

/// Fewer digits than this are never sent (`pincode-rs query limits`).
const MIN_DIGITS: usize = 4;

const MAX_DIGITS: usize = 128;

pub struct WakeLock {
    passcode: SharedPasscode,
    pin: String,
    length: Option<usize>,
    running: Option<Receiver<io::Result<Checked>>>,
    timer: slint::Timer,
}

fn locked_text() -> &'static str {
    "Too many wrong passcodes. Hold the power button to hand over to xochitl, which unlocks it with the tablet's PUK."
}

impl WakeLock {
    fn show(&self, ui: &AppWindow) {
        LockUi::get(ui).set_typed("•".repeat(self.pin.len()).into());
    }

    fn state(ui: &AppWindow, state: &str, message: &str) {
        let g = LockUi::get(ui);
        g.set_state(state.into());
        g.set_message(message.into());
    }

    /// Waking: ask for the passcode, if one is set. A check still running
    /// (it slept while checking) is let go.
    pub fn lock(&mut self, ui: &AppWindow) {
        self.pin.clear();
        self.running = None;
        self.timer.stop();
        let p = self.passcode.lock().unwrap_or_else(|e| e.into_inner());
        self.length = match p.length() {
            Ok(None) => return,
            Ok(length) => length,
            // Still ask: login says whether it's right.
            Err(e) => {
                eprintln!("nib-tablet: passcode length unknown ({e})");
                None
            }
        };
        let locked = p.attempts().is_ok_and(|a| a == Attempts::Locked);
        drop(p);
        let g = LockUi::get(ui);
        g.set_length(self.length.map_or(0, |n| n as i32));
        g.set_locked(true);
        if locked {
            Self::state(ui, "locked", locked_text());
        } else {
            Self::state(ui, "", "");
        }
        self.show(ui);
    }

    fn waiting(ui: &AppWindow) -> bool {
        let g = LockUi::get(ui);
        g.get_locked() && g.get_state().is_empty()
    }

    fn digit(this: &Rc<RefCell<Self>>, ui: &AppWindow, d: i32) {
        let mut s = this.borrow_mut();
        if !Self::waiting(ui) || s.pin.len() >= MAX_DIGITS {
            return;
        }
        s.pin.push(char::from(b'0' + d.clamp(0, 9) as u8));
        s.show(ui);
        // The known length is reached: no need to tap ✓.
        let full = s.length == Some(s.pin.len());
        drop(s);
        if full {
            Self::done(this, ui);
        }
    }

    fn back(&mut self, ui: &AppWindow) {
        if Self::waiting(ui) {
            self.pin.pop();
            self.show(ui);
        }
    }

    fn done(this: &Rc<RefCell<Self>>, ui: &AppWindow) {
        let mut s = this.borrow_mut();
        if !Self::waiting(ui) || s.pin.is_empty() {
            return;
        }
        if s.pin.len() < MIN_DIGITS {
            LockUi::get(ui).set_message(format!("At least {MIN_DIGITS} digits.").into());
            return;
        }
        let pin = std::mem::take(&mut s.pin);
        s.show(ui);
        Self::state(ui, "checking", "");
        let (tx, rx) = mpsc::channel();
        let passcode = s.passcode.clone();
        std::thread::spawn(move || {
            let checked = passcode.lock().unwrap_or_else(|e| e.into_inner()).login(&pin);
            let _ = tx.send(checked);
        });
        s.running = Some(rx);
        let (w, this2) = (ui.as_weak(), this.clone());
        s.timer.start(slint::TimerMode::Repeated, POLL, move || {
            let Some(ui) = w.upgrade() else { return };
            let done = this2.borrow_mut().poll();
            if let Some(checked) = done {
                this2.borrow().timer.stop();
                Self::checked(&ui, checked);
            }
        });
    }

    fn poll(&mut self) -> Option<io::Result<Checked>> {
        let rx = self.running.as_ref()?;
        let got = match rx.try_recv() {
            Ok(checked) => checked,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(io::Error::other("the check stopped")),
        };
        self.running = None;
        Some(got)
    }

    fn checked(ui: &AppWindow, checked: io::Result<Checked>) {
        match checked {
            Ok(Checked::Right) => {
                eprintln!("nib-tablet: unlocked after sleep");
                Self::state(ui, "", "");
                LockUi::get(ui).set_locked(false);
            }
            Ok(Checked::Wrong(Attempts::Locked)) => {
                eprintln!("nib-tablet: wrong passcode; the key store is locked");
                Self::state(ui, "locked", locked_text());
            }
            Ok(Checked::Wrong(left)) => {
                eprintln!("nib-tablet: wrong passcode ({left:?} left)");
                let more = if left == Attempts::Last { " One more wrong one locks the tablet until its PUK is entered." } else { "" };
                Self::state(ui, "", &format!("That isn't the passcode.{more}"));
            }
            Err(e) => {
                eprintln!("nib-tablet: can't check the passcode: {e}");
                Self::state(ui, "", &format!("Couldn't check the passcode ({e}). Try again."));
            }
        }
    }
}

/// Hook up `LockUi`.
pub fn attach(ui: &AppWindow, passcode: SharedPasscode) -> Rc<RefCell<WakeLock>> {
    let lock = Rc::new(RefCell::new(WakeLock { passcode, pin: String::new(), length: None, running: None, timer: slint::Timer::default() }));
    let g = LockUi::get(ui);
    let (w, l) = (ui.as_weak(), lock.clone());
    g.on_digit(move |d| {
        if let Some(ui) = w.upgrade() {
            WakeLock::digit(&l, &ui, d);
        }
    });
    let (w, l) = (ui.as_weak(), lock.clone());
    g.on_back(move || {
        if let Some(ui) = w.upgrade() {
            l.borrow_mut().back(&ui);
        }
    });
    let (w, l) = (ui.as_weak(), lock.clone());
    g.on_done(move || {
        if let Some(ui) = w.upgrade() {
            WakeLock::done(&l, &ui);
        }
    });
    lock
}
