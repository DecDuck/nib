//! The boot's passcode screen, before /home exists.
//!
//! nib starts at boot in xochitl's place (`scripts/tablet/nib.service`), while
//! the encrypted /home still waits for its key: `homecryptor.service` blocks on
//! the device passcode. Everything nib keeps (the library, its settings, the
//! account) lives in /home, so before [`app::build`](crate::app::build) can
//! run, this asks for the passcode and hands it to the key store
//! (`nib_system::Passcode`, i.e. `pincode-rs login`), which checks it. A right
//! one then answers homekey's password request (`nib_system::answer_asks`):
//! the key loads, /home mounts, and [`run`] returns for nib to start as usual.
//!
//! It is its own small window and loop: taps on the pad, a quality refresh per
//! change, no ink, no sleep. Nothing typed for [`IDLE_OFF`]: the tablet turns
//! off, since nothing else can (it would sit at boot until the battery is flat).
//!
//! When no passcode is set, or the key store is locked (only the PUK opens it,
//! which xochitl asks for), xochitl unlocks instead: nib exits with
//! [`XOCHITL`] and run-nib.sh starts xochitl, waits for /home and brings nib
//! back. The screen offers that too ("Unlock with xochitl").

use std::time::{Duration, Instant};

use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle as _, LogicalPosition};

use nib_system::{Attempts, Checked, Passcode};

use crate::app::UnlockWindow;
use crate::display::{Display, InputEvent};
use crate::geom::DirtyRect;
use crate::platform::SCALE_FACTOR;
use crate::refresh::{self, Refresh};
use crate::sleep::LONG_PRESS;
use crate::touch::{Gesture, Surface, Touch};

/// Exit code for "let xochitl unlock /home, then start nib again"
/// (run-nib.sh).
pub const XOCHITL: i32 = 76;

/// Fewer digits than this are never sent: no passcode is that short
/// (`pincode-rs query limits`).
const MIN_DIGITS: usize = 4;

/// Nothing typed for this long on the passcode screen: turn off.
pub const IDLE_OFF: Duration = Duration::from_secs(10 * 60);

/// How long /home may take to mount once the passcode was right.
const MOUNT_WAIT: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(60) };

/// How long Wi-Fi (NetworkManager, which keeps its state in /home) may take
/// to start after the unlock.
#[cfg(feature = "device")]
const SERVICES_WAIT: Duration = Duration::from_secs(30);

const TICK: Duration = Duration::from_millis(50);

/// How the passcode screen ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// /home is there: start nib.
    Unlocked,
    /// Let xochitl unlock (exit with [`XOCHITL`]).
    Xochitl,
    /// Quit (a long power press, or the tablet is turning off).
    Quit,
}

/// What the screen needs from the system.
pub struct Lock {
    pub passcode: Box<dyn Passcode>,
    /// True once /home is mounted.
    pub home_ready: Box<dyn Fn() -> bool>,
    /// Hand a right passcode to what waits for it to unlock /home (homekey's
    /// password request); how many requests took it (0: none waiting yet).
    pub release: Box<dyn FnMut(&str) -> std::io::Result<usize>>,
    /// Turn the tablet off (left at the passcode screen).
    pub power_off: Box<dyn FnMut()>,
}

/// True when /home isn't mounted yet: nib started at boot, before the unlock.
/// In the simulator, with `NIB_LOCKED` set (the fake passcode is 1234).
pub fn needed() -> bool {
    if cfg!(feature = "device") { !home_mounted() } else { std::env::var_os("NIB_LOCKED").is_some() }
}

/// /home is a mount point (the decrypted disk is mounted on it).
pub fn home_mounted() -> bool {
    std::fs::read_to_string("/proc/self/mounts").is_ok_and(|m| mounted_at(&m, "/home"))
}

fn mounted_at(mounts: &str, at: &str) -> bool {
    mounts.lines().any(|l| l.split_whitespace().nth(1) == Some(at))
}

/// The real tablet: pincode-rs, /proc/self/mounts, systemd.
#[cfg(feature = "device")]
pub fn device_lock() -> Lock {
    Lock {
        passcode: Box::new(nib_system::PincodeRs::default()),
        home_ready: Box::new(home_mounted),
        release: Box::new(|pin| nib_system::answer_asks(std::path::Path::new(nib_system::ASK_DIR), nib_system::HOMEKEY, pin)),
        power_off: Box::new(|| {
            eprintln!("nib-tablet: left at the passcode screen; turning off");
            if let Err(e) = std::process::Command::new("systemctl").arg("poweroff").status() {
                eprintln!("nib-tablet: can't turn off: {e}");
            }
        }),
    }
}

/// The simulator: a fake passcode, /home there at once.
#[cfg(not(feature = "device"))]
pub fn fake_lock() -> Lock {
    Lock {
        passcode: Box::new(nib_system::FakePasscode::new("1234")),
        home_ready: Box::new(|| true),
        release: Box::new(|_| Ok(1)),
        power_off: Box::new(|| eprintln!("nib-tablet: would turn off now")),
    }
}

/// Once unlocked: wait (a while) for the services nib opens next that only
/// start after /home: Wi-Fi.
#[cfg(feature = "device")]
pub fn wait_for_services() {
    let until = Instant::now() + SERVICES_WAIT;
    let active = || {
        std::process::Command::new("systemctl")
            .args(["is-active", "--quiet", "NetworkManager.service"])
            .status()
            .is_ok_and(|s| s.success())
    };
    while !active() {
        if Instant::now() >= until {
            eprintln!("nib-tablet: NetworkManager hasn't started; going on without waiting");
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// What the screen says for a wrong passcode.
fn wrong(left: Attempts) -> (&'static str, String) {
    match left {
        Attempts::Several => ("", "That isn't the passcode. Try again.".into()),
        Attempts::Last => ("", "That isn't the passcode. One more wrong one locks the tablet until its PUK is entered.".into()),
        Attempts::Locked => ("locked", locked_text()),
    }
}

fn locked_text() -> String {
    "Too many wrong passcodes. xochitl can unlock it with the tablet's PUK.".into()
}

/// The screen's state, kept in Rust: the digits never reach Slint.
struct Screen {
    lock: Lock,
    /// Digits in the passcode (`None`: not known).
    length: Option<usize>,
    pin: String,
    outcome: Option<Outcome>,
    /// Unlock was tapped (or the last digit typed): check on the next turn,
    /// after "Checking…" is on the glass.
    check: bool,
    /// A right passcode not yet taken by homekey's request.
    release: Option<String>,
}

impl Screen {
    fn show(&self, ui: &UnlockWindow) {
        ui.set_typed("•".repeat(self.pin.len()).into());
    }

    fn digit(&mut self, ui: &UnlockWindow, d: i32) {
        if self.check || !ui.get_state().is_empty() || self.pin.len() >= 128 {
            return;
        }
        self.pin.push(char::from(b'0' + d.clamp(0, 9) as u8));
        self.show(ui);
        // The known length is reached: no need to tap Unlock.
        if self.length == Some(self.pin.len()) {
            self.done(ui);
        }
    }

    fn back(&mut self, ui: &UnlockWindow) {
        if self.check || !ui.get_state().is_empty() {
            return;
        }
        self.pin.pop();
        self.show(ui);
    }

    fn done(&mut self, ui: &UnlockWindow) {
        if self.check || !ui.get_state().is_empty() || self.pin.is_empty() {
            return;
        }
        if self.pin.len() < MIN_DIGITS {
            ui.set_message(format!("At least {MIN_DIGITS} digits.").into());
            return;
        }
        self.check = true;
        ui.set_state("checking".into());
        ui.set_message("".into());
    }

    /// Hand the passcode to the key store (blocks a moment), and wait for
    /// /home when it was right.
    fn check(&mut self, ui: &UnlockWindow) {
        self.check = false;
        let pin = std::mem::take(&mut self.pin);
        self.show(ui);
        let checked = self.lock.passcode.login(&pin);
        match checked {
            Ok(Checked::Right) => {
                self.release = Some(pin);
                ui.set_state("unlocking".into());
            }
            Ok(Checked::Wrong(left)) => {
                eprintln!("nib-tablet: wrong passcode ({left:?} left)");
                let (state, text) = wrong(left);
                ui.set_state(state.into());
                ui.set_message(text.into());
            }
            Err(e) => {
                eprintln!("nib-tablet: can't check the passcode: {e}");
                ui.set_state("".into());
                ui.set_message(format!("Couldn't check the passcode ({e}). Try again, or unlock with xochitl.").into());
            }
        }
    }

    /// While "Unlocking…": done once /home is there.
    fn wait_for_home(&mut self, ui: &UnlockWindow) {
        let until = Instant::now() + MOUNT_WAIT;
        let mut next_try = Instant::now();
        while !(self.lock.home_ready)() {
            // homekey's request may not be up yet: try until it takes it.
            if let Some(pin) = self.release.as_deref().filter(|_| Instant::now() >= next_try) {
                match (self.lock.release)(pin) {
                    Ok(0) => next_try = Instant::now() + Duration::from_millis(500),
                    Ok(n) => {
                        eprintln!("nib-tablet: passcode handed to {n} password request(s)");
                        self.release = None;
                    }
                    Err(e) => {
                        eprintln!("nib-tablet: can't answer the password request: {e}");
                        next_try = Instant::now() + Duration::from_millis(500);
                    }
                }
            }
            if Instant::now() >= until {
                eprintln!("nib-tablet: the passcode was right but /home didn't mount; xochitl unlocks instead");
                ui.set_message("Your files didn't open. Handing over to xochitl.".into());
                self.outcome = Some(Outcome::Xochitl);
                self.release = None;
                return;
            }
            std::thread::sleep(TICK);
        }
        self.release = None;
        eprintln!("nib-tablet: unlocked");
        self.outcome = Some(Outcome::Unlocked);
    }
}

/// Show the passcode screen until it is unlocked, or handed to xochitl.
pub fn run(display: &mut dyn Display, window: &MinimalSoftwareWindow, lock: Lock) -> Result<Outcome, slint::PlatformError> {
    let length = match lock.passcode.length() {
        Ok(Some(n)) => Some(n),
        Ok(None) => {
            eprintln!("nib-tablet: no passcode is set; xochitl unlocks");
            return Ok(Outcome::Xochitl);
        }
        // Still ask: login says whether it's right.
        Err(e) => {
            eprintln!("nib-tablet: passcode length unknown ({e})");
            None
        }
    };
    let ui = UnlockWindow::new()?;
    ui.set_length(length.map_or(0, |n| n as i32));
    let locked = lock.passcode.attempts().is_ok_and(|a| a == Attempts::Locked);
    let screen = std::rc::Rc::new(std::cell::RefCell::new(Screen { lock, length, pin: String::new(), outcome: None, check: false, release: None }));
    if locked {
        ui.set_state("locked".into());
        ui.set_message(locked_text().into());
    }
    let (s, w) = (screen.clone(), ui.as_weak());
    ui.on_digit(move |d| {
        if let Some(ui) = w.upgrade() {
            s.borrow_mut().digit(&ui, d);
        }
    });
    let (s, w) = (screen.clone(), ui.as_weak());
    ui.on_back(move || {
        if let Some(ui) = w.upgrade() {
            s.borrow_mut().back(&ui);
        }
    });
    let (s, w) = (screen.clone(), ui.as_weak());
    ui.on_done(move || {
        if let Some(ui) = w.upgrade() {
            s.borrow_mut().done(&ui);
        }
    });
    let s = screen.clone();
    ui.on_use_xochitl(move || s.borrow_mut().outcome = Some(Outcome::Xochitl));
    ui.show()?;

    let mut touch = Touch::default();
    let mut input = Vec::new();
    let mut touched = Instant::now();
    let mut power_at: Option<Instant> = None;
    let mut first = true;
    let outcome = loop {
        slint::platform::update_timers_and_animations();
        input.clear();
        display.poll_input(&mut input);
        for &event in &input {
            touched = Instant::now();
            match event {
                InputEvent::Quit => break,
                InputEvent::PowerKey { pressed: true } => {
                    power_at.get_or_insert_with(Instant::now);
                }
                // Long: quit (run-nib.sh brings xochitl). Short: nothing to
                // sleep from yet.
                InputEvent::PowerKey { pressed: false } => {
                    if power_at.take().is_some_and(|t| t.elapsed() >= LONG_PRESS) {
                        screen.borrow_mut().outcome = Some(Outcome::Quit);
                    }
                }
                InputEvent::PointerDown { .. } | InputEvent::PointerMove { .. } | InputEvent::PointerUp { .. } | InputEvent::PointerExit => {
                    if let Some(g) = finger(&mut touch, event) {
                        tap(window, g);
                    }
                }
                _ => {}
            }
        }
        if input.contains(&InputEvent::Quit) {
            break Outcome::Quit;
        }
        let checking = screen.borrow().check;
        let unlocking = ui.get_state() == "unlocking";
        render(display, window, &ui, std::mem::take(&mut first));
        if checking {
            screen.borrow_mut().check(&ui);
            continue;
        }
        if unlocking {
            screen.borrow_mut().wait_for_home(&ui);
        }
        if let Some(outcome) = screen.borrow().outcome {
            render(display, window, &ui, false);
            break outcome;
        }
        if touched.elapsed() >= IDLE_OFF {
            (screen.borrow_mut().lock.power_off)();
            break Outcome::Quit;
        }
        display.wait(slint::platform::duration_until_next_timer_update().map_or(TICK, |d| d.min(TICK)));
    };
    ui.hide()?;
    Ok(outcome)
}

/// Finger input through the gesture recogniser: only taps matter here.
fn finger(touch: &mut Touch, event: InputEvent) -> Option<Gesture> {
    match event {
        InputEvent::PointerDown { x, y } => {
            touch.down(x, y, Surface::Ui);
            None
        }
        InputEvent::PointerMove { x, y } => touch.moved(x, y),
        InputEvent::PointerUp { x, y } => touch.up(x, y),
        _ => touch.cancel(0.0, 0.0),
    }
}

/// A tap reaches Slint as press, release and exit together (no pressed
/// state is ever drawn); anything else is ignored.
fn tap(window: &MinimalSoftwareWindow, gesture: Gesture) {
    let Gesture::Tap { x, y } = gesture else { return };
    let position = LogicalPosition::new(x / SCALE_FACTOR, y / SCALE_FACTOR);
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    window.dispatch_event(WindowEvent::PointerExited);
}

/// Render what changed straight into the panel and show it; the first frame
/// with a full refresh (whatever was on the glass goes).
fn render(display: &mut dyn Display, window: &MinimalSoftwareWindow, ui: &UnlockWindow, full: bool) {
    let s = SCALE_FACTOR;
    let fast = DirtyRect::from_bounds(
        ui.get_fast_x() * s,
        ui.get_fast_y() * s,
        (ui.get_fast_x() + ui.get_fast_width()) * s,
        (ui.get_fast_y() + ui.get_fast_height()) * s,
    );
    let mut parts: Vec<(DirtyRect, Refresh)> = Vec::new();
    window.draw_if_needed(|renderer| {
        let (panel, stride) = display.pixels_mut();
        let region = renderer.render(panel, stride);
        let (panel, stride) = display.pixels_mut();
        for (pos, size) in region.iter() {
            let rect = DirtyRect::new(pos.x as u32, pos.y as u32, size.width, size.height);
            // The dots fast, the rest with its quality waveform.
            parts.extend(refresh::fast_inside(panel, stride, rect, fast));
        }
    });
    if full {
        let (w, h) = display.size();
        display.present(DirtyRect::new(0, 0, w, h), Refresh::Full);
    } else if !parts.is_empty() {
        display.present_all(&parts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_found_in_mounts() {
        let mounts = "/dev/root / ext4 ro 0 0\n/dev/mapper/home-encrypted-disk /home ext4 rw 0 0\n";
        assert!(mounted_at(mounts, "/home"));
        assert!(!mounted_at("/dev/root / ext4 ro 0 0\n/dev/x /home/root/x ext4 rw 0 0\n", "/home"));
    }
}
