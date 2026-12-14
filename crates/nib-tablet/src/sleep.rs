//! Power key semantics, sleep state and when to sleep or turn off.
//!
//! Short press: sleep (or wake, when the platform did not really suspend).
//! Hold for [`LONG_PRESS`]: quit the app (run-nib.sh then restores xochitl).
//! Nothing touched for the time set in Settings > Sleep & power: sleep.
//!
//! Falling asleep is not one blocking step: the sleep screen is drawn and the
//! light goes off at once, then the suspend is attempted once the e-paper
//! power chip allows it (up to 30 s after the last refresh, see
//! `nib_system::Power::busy_for`). A refused suspend is retried, quickly a
//! few times, then every minute for as long as it takes: staying awake behind
//! the sleep screen would empty the battery. The power key still wakes.
//!
//! The battery is never run flat: on battery at [`OFF_PERCENT`] or less, nib
//! turns the tablet off ([`battery_empty`]). Asleep, nothing runs, so the
//! suspend sets an alarm ([`alarm_after`]) that wakes the tablet to check,
//! with the screen left as it is, and it goes back to sleep.

use std::time::{Duration, Instant};

use nib_system::BatteryStatus;

pub const LONG_PRESS: Duration = Duration::from_secs(2);
/// Time for the sleep screen's full refresh to finish before suspending.
const SETTLE: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_millis(1500) };
/// Extra wait after the power chip says it is free, so we never race it.
const MARGIN: Duration = Duration::from_millis(500);
/// Wait before retrying a suspend the kernel refused.
const RETRY: Duration = Duration::from_secs(2);
/// Quick retries of a refused suspend before retrying only every [`SLOW_RETRY`].
pub const MAX_TRIES: u32 = 5;
const SLOW_RETRY: Duration = Duration::from_secs(60);

/// On battery at this level or below, the tablet turns off.
pub const OFF_PERCENT: u8 = 4;
/// Asleep, how often the alarm wakes the tablet to check the battery; more
/// often once it is at [`NEAR_EMPTY`] or below.
const ALARM: Duration = Duration::from_secs(6 * 60 * 60);
const ALARM_NEAR_EMPTY: Duration = Duration::from_secs(60 * 60);
const NEAR_EMPTY: u8 = 15;

/// Whether the tablet should turn off now: on battery and nearly empty.
pub fn battery_empty(status: &BatteryStatus) -> bool {
    !status.plugged_in && status.percent <= OFF_PERCENT
}

/// How long to sleep before waking to check the battery, at `percent`.
pub fn alarm_after(percent: u8) -> Duration {
    if percent <= NEAR_EMPTY { ALARM_NEAR_EMPTY } else { ALARM }
}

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
    /// When the user last did something (awake), for sleeping when idle.
    active_at: Option<Instant>,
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

    /// The kernel refused to suspend: try again shortly, [`MAX_TRIES`]
    /// times, then every minute. Returns how long until the next try.
    pub fn suspend_failed(&mut self, now: Instant) -> Duration {
        self.tries += 1;
        let wait = if self.tries < MAX_TRIES { RETRY } else { SLOW_RETRY };
        self.suspend_at = Some(now + wait);
        wait
    }

    /// The alarm woke the tablet and it is staying asleep: suspend again
    /// (nothing was drawn, so the hardware lets it at once).
    pub fn sleep_again(&mut self, now: Instant) {
        self.suspend_at = Some(now);
        self.tries = 0;
    }

    /// Returns the frontlight level to restore.
    pub fn wake(&mut self) -> Option<u8> {
        self.suspend_at = None;
        self.active_at = None;
        self.saved_light.take()
    }

    /// The user did something.
    pub fn touched(&mut self, now: Instant) {
        self.active_at = Some(now);
    }

    /// True when awake and nothing has been touched for `after` (`None`:
    /// never sleep when idle). Time starts on the first call, and again on
    /// waking.
    pub fn idle_due(&mut self, now: Instant, after: Option<Duration>) -> bool {
        let since = *self.active_at.get_or_insert(now);
        !self.is_asleep() && after.is_some_and(|after| now.duration_since(since) >= after)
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
    fn refused_suspends_are_retried_quickly_then_every_minute() {
        let t = Instant::now();
        let mut s = Sleep::default();
        s.fall_asleep(40, t);
        assert!(s.ready_to_suspend(t, Duration::ZERO));
        for _ in 1..MAX_TRIES {
            assert_eq!(s.suspend_failed(t), RETRY);
            assert_eq!(s.deadline(), Some(t + RETRY));
            assert!(s.ready_to_suspend(t + RETRY, Duration::ZERO));
        }
        for _ in 0..3 {
            assert_eq!(s.suspend_failed(t), SLOW_RETRY, "never gives up: awake behind the sleep screen drains the battery");
            assert_eq!(s.deadline(), Some(t + SLOW_RETRY));
        }
        assert!(s.is_asleep(), "still on the sleep screen; power wakes it");
    }

    #[test]
    fn sleeps_when_idle() {
        let t = Instant::now();
        let min = Duration::from_secs(60);
        let mut s = Sleep::default();
        assert!(!s.idle_due(t, Some(min)), "time starts now");
        assert!(!s.idle_due(t + min - Duration::from_secs(1), Some(min)));
        s.touched(t + Duration::from_secs(30));
        assert!(!s.idle_due(t + min, Some(min)), "touching starts it again");
        assert!(s.idle_due(t + min + Duration::from_secs(30), Some(min)));
        assert!(!s.idle_due(t + 10 * min, None), "never");
        s.fall_asleep(40, t + 2 * min);
        assert!(!s.idle_due(t + 10 * min, Some(min)), "already asleep");
        s.wake();
        assert!(!s.idle_due(t + 10 * min, Some(min)), "waking starts it again");
        assert!(s.idle_due(t + 11 * min, Some(min)));
    }

    #[test]
    fn the_alarm_puts_it_straight_back_to_sleep() {
        let t = Instant::now();
        let mut s = Sleep::default();
        s.fall_asleep(40, t);
        assert!(s.ready_to_suspend(t, Duration::ZERO));
        s.sleep_again(t + ALARM);
        assert!(s.is_asleep(), "the light stays off, the sleep screen up");
        assert!(s.ready_to_suspend(t + ALARM, Duration::ZERO));
    }

    #[test]
    fn turns_off_on_battery_when_nearly_empty() {
        let status = |percent, plugged_in| BatteryStatus {
            percent,
            plugged_in,
            state: nib_system::ChargeState::Discharging,
            temperature_c: None,
            seconds_remaining: None,
        };
        assert!(battery_empty(&status(OFF_PERCENT, false)));
        assert!(battery_empty(&status(0, false)));
        assert!(!battery_empty(&status(OFF_PERCENT + 1, false)));
        assert!(!battery_empty(&status(1, true)), "not while plugged in");
        assert_eq!(alarm_after(80), ALARM);
        assert_eq!(alarm_after(NEAR_EMPTY), ALARM_NEAR_EMPTY, "checked hourly near the end");
    }
}
