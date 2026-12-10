//! Power key semantics and sleep state.
//!
//! Short press: sleep (or wake, when the platform did not really suspend).
//! Hold for [`LONG_PRESS`]: quit the app (run-nib.sh then restores xochitl).
//!
//! Falling asleep is not one blocking step: the sleep screen is drawn and the
//! light goes off at once, then the suspend is attempted once the e-paper
//! power chip allows it (up to 30 s after the last refresh, see
//! `nib_system::Power::busy_for`). A refused suspend is retried; the sleep
//! screen stays up the whole time and the power key still wakes.

use std::time::{Duration, Instant};

pub const LONG_PRESS: Duration = Duration::from_secs(2);
/// Time for the sleep screen's full refresh to finish before suspending.
const SETTLE: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_millis(1500) };
/// Extra wait after the power chip says it is free, so we never race it.
const MARGIN: Duration = Duration::from_millis(500);
/// Wait before retrying a suspend the kernel refused.
const RETRY: Duration = Duration::from_secs(2);
/// Refused suspends in a row before giving up (the sleep screen stays).
pub const MAX_TRIES: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    None,
    /// Go to sleep, or wake if already asleep.
    Toggle,
    Quit,
}

#[derive(Debug, Default)]
pub struct Sleep {
    pressed_at: Option<Instant>,
    /// Frontlight level to restore on wake; `Some` while asleep.
    saved_light: Option<u8>,
    /// When to (next) try suspending; `None` = not pending.
    suspend_at: Option<Instant>,
    /// Refused suspends since falling asleep.
    tries: u32,
}

impl Sleep {
    pub fn on_power_key(&mut self, pressed: bool, now: Instant) -> PowerAction {
        if pressed {
            self.pressed_at.get_or_insert(now);
            return PowerAction::None;
        }
        match self.pressed_at.take() {
            Some(t) if now.duration_since(t) >= LONG_PRESS => PowerAction::Quit,
            Some(_) => PowerAction::Toggle,
            // Release without a press: the waking press was swallowed by the
            // systemd sleep hook. Nothing to do.
            None => PowerAction::None,
        }
    }

    pub fn is_asleep(&self) -> bool {
        self.saved_light.is_some()
    }

    /// The sleep screen is up and the light off: suspend soon.
    pub fn fall_asleep(&mut self, light: u8, now: Instant) {
        self.saved_light = Some(light);
        self.suspend_at = Some(now + SETTLE);
        self.tries = 0;
    }

    /// When [`Self::ready_to_suspend`] next has something to do.
    pub fn deadline(&self) -> Option<Instant> {
        self.suspend_at
    }

    /// True when it is time to suspend now. `busy` is how long the hardware
    /// still refuses to; if it does, the attempt is put off until it won't.
    pub fn ready_to_suspend(&mut self, now: Instant, busy: Duration) -> bool {
        if !self.suspend_at.is_some_and(|t| t <= now) {
            return false;
        }
        if !busy.is_zero() {
            self.suspend_at = Some(now + busy + MARGIN);
            return false;
        }
        self.suspend_at = None;
        true
    }

    /// The kernel refused to suspend: try again shortly, up to [`MAX_TRIES`].
    /// Returns false once it has given up.
    pub fn suspend_failed(&mut self, now: Instant) -> bool {
        self.tries += 1;
        let again = self.tries < MAX_TRIES;
        self.suspend_at = again.then_some(now + RETRY);
        again
    }

    /// Returns the frontlight level to restore.
    pub fn wake(&mut self) -> Option<u8> {
        self.suspend_at = None;
        self.saved_light.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_and_long_press() {
        let t = Instant::now();
        let mut s = Sleep::default();
        assert_eq!(s.on_power_key(true, t), PowerAction::None);
        assert_eq!(s.on_power_key(false, t + Duration::from_millis(200)), PowerAction::Toggle);
        s.on_power_key(true, t);
        assert_eq!(s.on_power_key(false, t + LONG_PRESS), PowerAction::Quit);
    }

    #[test]
    fn stray_release_is_ignored() {
        let mut s = Sleep::default();
        assert_eq!(s.on_power_key(false, Instant::now()), PowerAction::None);
    }

    #[test]
    fn remembers_light_while_asleep() {
        let mut s = Sleep::default();
        s.fall_asleep(70, Instant::now());
        assert!(s.is_asleep());
        assert_eq!(s.wake(), Some(70));
        assert!(!s.is_asleep());
        assert_eq!(s.deadline(), None, "waking cancels a pending suspend");
    }

    #[test]
    fn waits_for_busy_hardware_then_suspends_once() {
        let t = Instant::now();
        let mut s = Sleep::default();
        s.fall_asleep(40, t);
        let busy = Duration::from_secs(20);
        assert!(!s.ready_to_suspend(t, busy), "power chip still busy");
        let at = s.deadline().unwrap();
        assert_eq!(at, t + busy + MARGIN);
        assert!(!s.ready_to_suspend(at - Duration::from_millis(1), Duration::ZERO), "not before the deadline");
        assert!(s.ready_to_suspend(at, Duration::ZERO));
        assert!(!s.ready_to_suspend(at, Duration::ZERO), "one attempt per deadline");
    }

    #[test]
    fn refused_suspends_are_retried_then_given_up() {
        let t = Instant::now();
        let mut s = Sleep::default();
        s.fall_asleep(40, t);
        assert!(s.ready_to_suspend(t, Duration::ZERO));
        for _ in 1..MAX_TRIES {
            assert!(s.suspend_failed(t));
            assert_eq!(s.deadline(), Some(t + RETRY));
            assert!(s.ready_to_suspend(t + RETRY, Duration::ZERO));
        }
        assert!(!s.suspend_failed(t), "gives up after MAX_TRIES");
        assert_eq!(s.deadline(), None);
        assert!(s.is_asleep(), "still on the sleep screen; power wakes it");
    }
}
