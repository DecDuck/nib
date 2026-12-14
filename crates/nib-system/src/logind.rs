//! Suspend through systemd-logind, so reMarkable's systemd sleep hooks run:
//! they switch to the sleep wake-source set (power key, cover, charger, RTC),
//! force charger mode, pause kernel autosleep, and swallow the waking
//! power-key press. Writing `mem` to /sys/power/state directly would skip them.
//!
//! The e-paper power chip (`g2194-regulator`) keeps its VPDD rail up for
//! 30 s after each refresh and fails the suspend with -EAGAIN until then
//! ("Can't suspend, vpdd timer running"). logind still reports a wake-up
//! when that happens, so [`LogindPower::suspend`] checks the kernel's
//! suspend counter to tell a real sleep from a refused one, and
//! [`LogindPower::busy_for`] reads the chip's remaining time.
//!
//! The wake-up alarm is a timerfd on `CLOCK_BOOTTIME_ALARM` (needs
//! `CAP_WAKE_ALARM`: root): the kernel's alarmtimer sets the RTC from it
//! as the system suspends, and the RTC is one of the sleep wake sources. If
//! it has expired after resume, it is what woke the device.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::time::Duration;

use zbus::blocking::{Connection, Proxy};

use crate::{Power, SuspendOutcome};

const DEST: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const IFACE: &str = "org.freedesktop.login1.Manager";
/// Incremented by the kernel after each suspend that really happened.
const SUSPEND_SUCCESS: &str = "/sys/power/suspend_stats/success";
/// The e-paper PMIC's driver; each bound device has a `vpdd_timeout_ms`.
const PMIC_DRIVER: &str = "/sys/bus/i2c/drivers/g2194-regulator";

fn to_io(e: zbus::Error) -> io::Error {
    io::Error::other(e)
}

fn read_u64(path: &std::path::Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub struct LogindPower {
    conn: Connection,
    /// `vpdd_timeout_ms` of the e-paper PMIC, if this device has one.
    vpdd: Option<PathBuf>,
}

/// The PMIC's remaining-time file, found through its driver.
fn find_vpdd() -> Option<PathBuf> {
    std::fs::read_dir(PMIC_DRIVER).ok()?.flatten().map(|e| e.path().join("vpdd_timeout_ms")).find(|p| p.exists())
}

impl LogindPower {
    pub fn connect() -> io::Result<Self> {
        Ok(Self { conn: Connection::system().map_err(to_io)?, vpdd: find_vpdd() })
    }

    fn manager(&self) -> io::Result<Proxy<'_>> {
        Proxy::new(&self.conn, DEST, PATH, IFACE).map_err(to_io)
    }
}

/// An alarm that wakes the system `after` from now, even from suspend.
/// Closing it cancels it.
fn alarm(after: Duration) -> io::Result<OwnedFd> {
    // SAFETY: plain syscalls; the descriptor is owned as soon as it exists.
    let fd = unsafe { libc::timerfd_create(libc::CLOCK_BOOTTIME_ALARM, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // A zero time would disarm it.
    let after = after.max(Duration::from_secs(1));
    let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    let value = libc::timespec { tv_sec: after.as_secs() as _, tv_nsec: after.subsec_nanos() as _ };
    let spec = libc::itimerspec { it_interval: zero, it_value: value };
    if unsafe { libc::timerfd_settime(fd.as_raw_fd(), 0, &spec, std::ptr::null_mut()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// Whether the alarm has gone off (non-blocking).
fn rang(fd: &OwnedFd) -> bool {
    let mut count = 0u64;
    // SAFETY: reads 8 bytes into a u64, as timerfd(2) says.
    let n = unsafe { libc::read(fd.as_raw_fd(), (&raw mut count).cast(), 8) };
    n == 8 && count > 0
}

impl Power for LogindPower {
    /// What is left of the PMIC's VPDD timer (0 when idle or unknown).
    fn busy_for(&self) -> Duration {
        self.vpdd.as_deref().and_then(read_u64).map_or(Duration::ZERO, Duration::from_millis)
    }

    /// Ask logind to suspend, then block until its `PrepareForSleep(false)`
    /// signal says the system is awake again (or never went to sleep).
    fn suspend(&mut self, wake: Option<Duration>) -> io::Result<SuspendOutcome> {
        // Without the alarm the device still sleeps, it just won't wake by itself.
        let alarm = wake.and_then(|after| {
            alarm(after).inspect_err(|e| eprintln!("nib-system: no wake-up alarm ({e}); sleeping without one")).ok()
        });
        let before = read_u64(SUSPEND_SUCCESS.as_ref());
        let manager = self.manager()?;
        // Subscribe before asking, so the resume signal cannot be missed.
        let mut signals = manager.receive_signal("PrepareForSleep").map_err(to_io)?;
        manager.call_method("Suspend", &(false,)).map_err(to_io)?;
        for msg in &mut signals {
            if let Ok(false) = msg.body().deserialize::<bool>() {
                let after = read_u64(SUSPEND_SUCCESS.as_ref());
                return Ok(match (before, after) {
                    (Some(b), Some(a)) if a == b => SuspendOutcome::Failed,
                    _ if alarm.as_ref().is_some_and(rang) => SuspendOutcome::Alarm,
                    _ => SuspendOutcome::Resumed,
                });
            }
        }
        Err(io::Error::other("logind signal stream ended before resume"))
    }

    fn power_off(&mut self) -> io::Result<()> {
        self.manager()?.call_method("PowerOff", &(false,)).map_err(to_io)?;
        Ok(())
    }
}
