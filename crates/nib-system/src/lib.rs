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
mod wifi;

use std::io;

pub use battery::{BatteryStatus, ChargeState, SysfsBattery};
pub use fake::{FakeBattery, FakeFrontlight, FakePower};
pub use frontlight::SysfsFrontlight;
#[cfg(feature = "logind")]
pub use logind::LogindPower;
#[cfg(feature = "networkmanager")]
pub use networkmanager::NmWifi;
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
    /// The device slept and has woken up again (power key, cover, charger…).
    Resumed,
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

    /// Put the device to sleep. On real hardware this blocks until resume.
    fn suspend(&mut self) -> io::Result<SuspendOutcome>;
}
