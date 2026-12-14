//! Paper Pro system services behind small traits, so the UI runs the same in
//! the simulator (fakes) and on the tablet (sysfs, systemd-logind, NetworkManager).
//!
//! See `docs/system-apis.md` for the device survey these are based on.

mod battery;
mod fake;
mod frontlight;
#[cfg(feature = "logind")]
mod logind;
#[cfg(feature = "networkmanager")]
mod networkmanager;
mod passcode;
mod storage;
mod wifi;

use std::io;

pub use battery::{BatteryStatus, ChargeState, SysfsBattery};
pub use fake::{FakeBattery, FakeFrontlight, FakePower};
pub use frontlight::SysfsFrontlight;
#[cfg(feature = "logind")]
pub use logind::LogindPower;
#[cfg(feature = "networkmanager")]
pub use networkmanager::NmWifi;
pub use passcode::{Attempts, Checked, FakePasscode, Passcode, PincodeRs, ASK_DIR, HOMEKEY};
#[cfg(unix)]
pub use passcode::answer_asks;
pub use storage::{disk_space, Space};
pub use wifi::{FakeWifi, Wifi, WifiNetwork, WifiState};

/// Reading/front light, as a perceptual percentage.
pub trait Frontlight {
    /// 0 = off, 100 = full.
    fn percent(&self) -> io::Result<u8>;
    fn set_percent(&mut self, percent: u8) -> io::Result<()>;
}

pub trait Battery {
    fn status(&self) -> io::Result<BatteryStatus>;

    /// Cheap check of just the charger cable, for polling often. Defaults to
    /// a full [`Self::status`] read.
    fn plugged_in(&self) -> io::Result<bool> {
        Ok(self.status()?.plugged_in)
    }
}

/// What happened when the app asked to sleep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendOutcome {
    /// The device slept and something woke it (power key, cover, charger…).
    Resumed,
    /// The device slept and woke by itself: the alarm passed to
    /// [`Power::suspend`] went off. Nobody is looking: check what needs
    /// checking and sleep again.
    Alarm,
    /// Nothing was suspended (simulator): stay on the sleep screen until the
    /// user presses power again.
    StayAsleep,
    /// The kernel refused to suspend (a device was busy) and the system never
    /// slept. Try again later, see [`Power::busy_for`].
    Failed,
}

pub trait Power {
    /// How long until a suspend can succeed. On the Paper Pro the e-paper
    /// power chip refuses to suspend for up to 30 s after a screen refresh.
    fn busy_for(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }

    /// Put the device to sleep; with an `alarm`, it wakes by itself that long
    /// from now unless something wakes it sooner. On real hardware this blocks
    /// until resume.
    fn suspend(&mut self, alarm: Option<std::time::Duration>) -> io::Result<SuspendOutcome>;

    /// Turn the device off. Returns once the system has started shutting
    /// down, which then stops this process; an error if it can't.
    fn power_off(&mut self) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "can't power off"))
    }
}
