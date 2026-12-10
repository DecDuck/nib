//! In-memory stand-ins for the simulator and tests.

use std::io;

use crate::{Battery, BatteryStatus, ChargeState, Frontlight, Power, SuspendOutcome};

#[derive(Debug, Default)]
pub struct FakeFrontlight {
    pub percent: u8,
}

impl Frontlight for FakeFrontlight {
    fn percent(&self) -> io::Result<u8> {
        Ok(self.percent)
    }

    fn set_percent(&mut self, percent: u8) -> io::Result<()> {
        self.percent = percent.min(100);
        Ok(())
    }
}

#[derive(Debug)]
pub struct FakeBattery {
    pub status: BatteryStatus,
}

impl Default for FakeBattery {
    fn default() -> Self {
        let status = BatteryStatus {
            percent: 80,
            state: ChargeState::Discharging,
            plugged_in: false,
            temperature_c: Some(25.0),
            seconds_remaining: None,
        };
        Self { status }
    }
}

impl Battery for FakeBattery {
    fn status(&self) -> io::Result<BatteryStatus> {
        Ok(self.status)
    }
}

/// Never really sleeps: the app shows its sleep screen until power is pressed again.
#[derive(Debug, Default)]
pub struct FakePower {
    pub suspends: u32,
}

impl Power for FakePower {
    fn suspend(&mut self) -> io::Result<SuspendOutcome> {
        self.suspends += 1;
        Ok(SuspendOutcome::StayAsleep)
    }
}
