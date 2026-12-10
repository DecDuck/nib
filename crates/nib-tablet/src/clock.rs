//! Status-bar clock and the home page's date line.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slint::ComponentHandle as _;

use crate::app::AppWindow;

/// Checked often enough that the minute flips promptly; the UI only redraws
/// (and the panel only refreshes) when the text actually changes.
const TICK: Duration = Duration::from_secs(5);

const DAYS: [&str; 7] = ["Thursday", "Friday", "Saturday", "Sunday", "Monday", "Tuesday", "Wednesday"];
const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

#[derive(Debug, PartialEq)]
struct Civil {
    year: i64,
    month: u32,
    day: u32,
    /// 0 = Thursday (1970-01-01 was one), matching [`DAYS`].
    weekday: u32,
    hour: u32,
    minute: u32,
}

/// Seconds since the epoch → calendar fields (proleptic Gregorian, UTC).
fn civil(secs: i64) -> Civil {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's days_from_civil, inverted.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    Civil {
        year,
        month,
        day,
        weekday: days.rem_euclid(7) as u32,
        hour: (rem / 3600) as u32,
        minute: (rem % 3600 / 60) as u32,
    }
}

/// Seconds east of UTC for the device's configured zone.
#[cfg(feature = "device")]
fn utc_offset(now: i64) -> i64 {
    // SAFETY: localtime_r only writes the tm we hand it.
    unsafe {
        let t = now as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() { 0 } else { tm.tm_gmtoff }
    }
}

/// The simulator shows UTC.
#[cfg(not(feature = "device"))]
fn utc_offset(_: i64) -> i64 {
    0
}

fn epoch_secs(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn now_local() -> Civil {
    let now = epoch_secs(SystemTime::now());
    civil(now + utc_offset(now))
}

/// Short "when" for file lists: `today 14:05`, `yesterday`, `3 Dec`, or
/// `3 Dec 2025` for another year.
pub fn describe(t: SystemTime) -> String {
    let now = epoch_secs(SystemTime::now());
    let then = epoch_secs(t);
    describe_at(then + utc_offset(then), now + utc_offset(now))
}

/// [`describe`] with both times already in local seconds.
fn describe_at(then: i64, now: i64) -> String {
    let (c, today) = (civil(then), civil(now));
    match now.div_euclid(86_400) - then.div_euclid(86_400) {
        0 => format!("today {}", time_text(&c)),
        1 => "yesterday".into(),
        _ if c.year == today.year => format!("{} {}", c.day, &MONTHS[c.month as usize - 1][..3]),
        _ => format!("{} {} {}", c.day, &MONTHS[c.month as usize - 1][..3], c.year),
    }
}

fn time_text(c: &Civil) -> String {
    format!("{:02}:{:02}", c.hour, c.minute)
}

fn date_text(c: &Civil) -> String {
    format!("{} {} {}", DAYS[c.weekday as usize], c.day, MONTHS[c.month as usize - 1])
}

fn update(ui: &AppWindow) {
    let c = now_local();
    let (time, date) = (time_text(&c), date_text(&c));
    if ui.get_time() != time.as_str() {
        ui.set_time(time.into());
    }
    if ui.get_date() != date.as_str() {
        ui.set_date(date.into());
    }
}

/// Set the clock now and keep it current. Keep the timer alive.
pub fn attach(ui: &AppWindow) -> slint::Timer {
    update(ui);
    let timer = slint::Timer::default();
    let weak = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, TICK, move || {
        if let Some(ui) = weak.upgrade() {
            update(&ui);
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_known_dates() {
        let c = civil(0);
        assert_eq!((c.year, c.month, c.day, DAYS[c.weekday as usize]), (1970, 1, 1, "Thursday"));
        // 2026-12-10 14:05 UTC.
        let c = civil(1_796_911_500);
        assert_eq!(date_text(&c), "Thursday 10 December");
        assert_eq!(time_text(&c), "14:05");
        assert_eq!(c.year, 2026);
        let at = |d: i64, h: i64| 1_796_860_800 + d * 86_400 + h * 3600; // 2026-12-10 00:00
        assert_eq!(describe_at(at(0, 9), at(0, 14)), "today 09:00");
        assert_eq!(describe_at(at(-1, 23), at(0, 1)), "yesterday");
        assert_eq!(describe_at(at(-7, 12), at(0, 12)), "3 Dec");
        assert_eq!(describe_at(at(-400, 12), at(0, 12)), "5 Nov 2025");
        // Leap day.
        let c = civil(951_782_400);
        assert_eq!((c.year, c.month, c.day), (2000, 2, 29));
    }
}
