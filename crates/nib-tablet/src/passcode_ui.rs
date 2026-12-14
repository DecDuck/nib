//! Settings > Passcode: how long the device passcode is, and changing it
//! (the current one, the new one, the new one again). The key store
//! (`nib_system::Passcode`, pincode-rs on the tablet) is slow enough to show
//! "Changing…", so the change runs on a thread of its own.
//!
//! The digits stay here, never in Slint (`PasscodeUi.typed` is a dot per
//! digit), and are dropped as soon as the dialog closes.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use slint::{ComponentHandle as _, Global as _};

use nib_system::{Attempts, Checked, Passcode};

use crate::app::{AppWindow, PasscodeUi};

pub type SharedPasscode = Arc<Mutex<Box<dyn Passcode>>>;

const POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Closed,
    Old,
    New,
    Again,
    Busy,
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Step::Closed => "",
            Step::Old => "old",
            Step::New => "new",
            Step::Again => "again",
            Step::Busy => "busy",
        }
    }
}

/// How a change ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Changed {
    Done,
    Wrong(Attempts),
    Failed(String),
}

struct Flow {
    passcode: SharedPasscode,
    step: Step,
    typed: String,
    old: String,
    new: String,
    /// Digits in the current passcode (`None`: none set, or unknown).
    length: Option<usize>,
    limits: (usize, usize),
    running: Option<Receiver<Changed>>,
    timer: slint::Timer,
}

impl Flow {
    fn show(&self, ui: &AppWindow) {
        let g = PasscodeUi::get(ui);
        g.set_step(self.step.name().into());
        g.set_typed("•".repeat(self.typed.len()).into());
        g.set_length(self.length.map_or(0, |n| n as i32));
    }

    fn message(ui: &AppWindow, text: &str) {
        PasscodeUi::get(ui).set_message(text.into());
    }

    /// Forget every digit.
    fn clear(&mut self) {
        self.typed.clear();
        self.old.clear();
        self.new.clear();
    }

    fn check(&mut self, ui: &AppWindow) {
        let p = self.passcode.lock().unwrap_or_else(|e| e.into_inner());
        self.length = p.length().unwrap_or_else(|e| {
            eprintln!("nib-tablet: passcode length unknown: {e}");
            None
        });
        self.limits = p.limits().unwrap_or((4, 128));
        drop(p);
        self.show(ui);
    }

    fn open(&mut self, ui: &AppWindow) {
        if self.step != Step::Closed {
            return;
        }
        self.clear();
        self.step = Step::Old;
        PasscodeUi::get(ui).set_status("".into());
        Self::message(ui, "");
        self.show(ui);
    }

    fn cancel(&mut self, ui: &AppWindow) {
        // A change already running finishes; it only can't be shown.
        self.clear();
        self.step = Step::Closed;
        self.show(ui);
    }

    fn digit(&mut self, ui: &AppWindow, d: i32) {
        if !matches!(self.step, Step::Old | Step::New | Step::Again) || self.typed.len() >= self.limits.1 {
            return;
        }
        self.typed.push(char::from(b'0' + d.clamp(0, 9) as u8));
        self.show(ui);
        if self.step == Step::Old && self.length == Some(self.typed.len()) {
            self.next(ui);
        }
    }

    fn back(&mut self, ui: &AppWindow) {
        self.typed.pop();
        self.show(ui);
    }

    fn next(&mut self, ui: &AppWindow) {
        let typed = std::mem::take(&mut self.typed);
        let short = typed.len() < self.limits.0;
        match self.step {
            Step::Old | Step::New if short => {
                self.typed = typed;
                Self::message(ui, &format!("At least {} digits.", self.limits.0));
            }
            Step::Old => {
                self.old = typed;
                self.step = Step::New;
                Self::message(ui, "");
            }
            Step::New => {
                self.new = typed;
                self.step = Step::Again;
                Self::message(ui, "");
            }
            Step::Again if typed != self.new => {
                self.new.clear();
                self.step = Step::New;
                Self::message(ui, "They didn't match. Type the new one again.");
            }
            Step::Again => {
                self.step = Step::Busy;
                Self::message(ui, "");
                let (old, new) = (std::mem::take(&mut self.old), std::mem::take(&mut self.new));
                self.start(old, new);
            }
            Step::Closed | Step::Busy => self.typed = typed,
        }
        self.show(ui);
    }

    /// Change it on a thread; then make sure the new one is the one that works.
    fn start(&mut self, old: String, new: String) {
        let (tx, rx) = mpsc::channel();
        let passcode = self.passcode.clone();
        std::thread::spawn(move || {
            let mut p = passcode.lock().unwrap_or_else(|e| e.into_inner());
            let changed = match p.change(&old, &new) {
                Ok(Checked::Right) => match p.login(&new) {
                    Ok(Checked::Right) => Changed::Done,
                    _ => Changed::Failed("the key store didn't take the new one".into()),
                },
                Ok(Checked::Wrong(left)) => Changed::Wrong(left),
                Err(e) => Changed::Failed(e.to_string()),
            };
            let _ = tx.send(changed);
        });
        self.running = Some(rx);
    }

    /// The change finished: say how.
    fn finished(&mut self, ui: &AppWindow, changed: Changed) {
        let g = PasscodeUi::get(ui);
        match changed {
            Changed::Done => {
                eprintln!("nib-tablet: passcode changed");
                self.clear();
                self.step = Step::Closed;
                g.set_status("Passcode changed.".into());
                self.check(ui);
            }
            Changed::Wrong(Attempts::Locked) => {
                self.clear();
                self.step = Step::Closed;
                g.set_status("Too many wrong passcodes: the tablet is locked. When it starts, xochitl unlocks it with its PUK.".into());
            }
            Changed::Wrong(left) => {
                self.clear();
                self.step = Step::Old;
                let more = if left == Attempts::Last { " One more wrong one locks the tablet until its PUK is entered." } else { "" };
                Self::message(ui, &format!("That isn't the current passcode.{more}"));
            }
            Changed::Failed(e) => {
                eprintln!("nib-tablet: passcode change failed: {e}");
                self.clear();
                self.step = Step::Old;
                Self::message(ui, &format!("Couldn't change it ({e}). The current one may still work."));
            }
        }
        self.show(ui);
    }

    /// While a change runs: has it finished?
    fn poll(&mut self) -> Option<Changed> {
        let rx = self.running.as_ref()?;
        match rx.try_recv() {
            Ok(changed) => {
                self.running = None;
                Some(changed)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.running = None;
                Some(Changed::Failed("it stopped".into()))
            }
        }
    }
}

/// Hook up `PasscodeUi`.
pub fn attach(ui: &AppWindow, passcode: SharedPasscode) {
    let flow = Rc::new(RefCell::new(Flow {
        passcode,
        step: Step::Closed,
        typed: String::new(),
        old: String::new(),
        new: String::new(),
        length: None,
        limits: (4, 128),
        running: None,
        timer: slint::Timer::default(),
    }));
    let g = PasscodeUi::get(ui);
    let on = |f: fn(&mut Flow, &AppWindow)| {
        let (w, flow) = (ui.as_weak(), flow.clone());
        move || {
            if let Some(ui) = w.upgrade() {
                f(&mut flow.borrow_mut(), &ui);
            }
        }
    };
    g.on_check(on(Flow::check));
    g.on_back(on(Flow::back));
    g.on_cancel(on(Flow::cancel));
    let (w, f) = (ui.as_weak(), flow.clone());
    g.on_digit(move |d| {
        if let Some(ui) = w.upgrade() {
            f.borrow_mut().digit(&ui, d);
        }
    });
    let (w, f) = (ui.as_weak(), flow.clone());
    g.on_open(move || {
        if let Some(ui) = w.upgrade() {
            f.borrow_mut().open(&ui);
        }
    });
    // Next may start a change: then watch for its end.
    let (w, f) = (ui.as_weak(), flow.clone());
    g.on_next(move || {
        let Some(ui) = w.upgrade() else { return };
        f.borrow_mut().next(&ui);
        if f.borrow().running.is_none() {
            return;
        }
        let (w, f2) = (w.clone(), f.clone());
        f.borrow().timer.start(slint::TimerMode::Repeated, POLL, move || {
            let Some(ui) = w.upgrade() else { return };
            let done = f2.borrow_mut().poll();
            if let Some(changed) = done {
                f2.borrow().timer.stop();
                f2.borrow_mut().finished(&ui, changed);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use nib_system::FakePasscode;

    fn flow(pin: &str) -> Flow {
        Flow {
            passcode: Arc::new(Mutex::new(Box::new(FakePasscode::new(pin)))),
            step: Step::Old,
            typed: String::new(),
            old: String::new(),
            new: String::new(),
            length: Some(pin.len()),
            limits: (4, 128),
            running: None,
            timer: slint::Timer::default(),
        }
    }

    /// The change thread's answer, waited for.
    fn wait(f: &mut Flow) -> Changed {
        for _ in 0..200 {
            if let Some(c) = f.poll() {
                return c;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the change never finished");
    }

    #[test]
    fn a_change_checks_the_old_one_and_uses_the_new_one() {
        let mut f = flow("1234");
        f.start("1234".into(), "567890".into());
        assert_eq!(wait(&mut f), Changed::Done);
        assert_eq!(f.passcode.lock().unwrap().length().unwrap(), Some(6));
        f.start("0000".into(), "1111".into());
        assert_eq!(wait(&mut f), Changed::Wrong(Attempts::Several));
    }
}
