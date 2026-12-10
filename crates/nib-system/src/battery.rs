//! Battery status from sysfs `power_supply` uevent files: the MAX1726x fuel
//! gauge for charge, the MAX77963 charger for whether a cable is plugged in.

use std::fs;
use std::io;
use std::path::PathBuf;

use crate::Battery;

pub const GAUGE_DIR: &str = "/sys/class/power_supply/max1726x_battery";
pub const CHARGER_DIR: &str = "/sys/class/power_supply/max77963-charger";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeState {
    Charging,
    Discharging,
    Full,
    NotCharging,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BatteryStatus {
    /// 0..=100.
    pub percent: u8,
    pub state: ChargeState,
    /// A charger cable is connected.
    pub plugged_in: bool,
    /// Pack temperature in °C, if reported.
    pub temperature_c: Option<f32>,
    /// Estimated seconds until empty (discharging) or full (charging).
    pub seconds_remaining: Option<u32>,
}

/// Value of `POWER_SUPPLY_<key>=` in a uevent file.
fn field<'a>(uevent: &'a str, key: &str) -> Option<&'a str> {
    uevent.lines().find_map(|l| l.strip_prefix("POWER_SUPPLY_")?.strip_prefix(key)?.strip_prefix('='))
}

/// Parse the fuel gauge's uevent, plus the charger's `ONLINE` flag if known.
pub fn parse(gauge: &str, charger: Option<&str>) -> io::Result<BatteryStatus> {
    let percent: u8 = field(gauge, "CAPACITY")
        .and_then(|v| v.parse::<i32>().ok())
        .map(|v| v.clamp(0, 100) as u8)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "battery uevent has no CAPACITY"))?;
    let state = match field(gauge, "STATUS") {
        Some("Charging") => ChargeState::Charging,
        Some("Discharging") => ChargeState::Discharging,
        Some("Full") => ChargeState::Full,
        Some("Not charging") => ChargeState::NotCharging,
        _ => ChargeState::Unknown,
    };
    let plugged_in = match charger.and_then(|c| field(c, "ONLINE")) {
        Some(v) => v == "1",
        None => matches!(state, ChargeState::Charging | ChargeState::Full),
    };
    let temperature_c = field(gauge, "TEMP").and_then(|v| v.parse::<f32>().ok()).map(|t| t / 10.0);
    let key = if state == ChargeState::Charging { "TIME_TO_FULL_NOW" } else { "TIME_TO_EMPTY_AVG" };
    let seconds_remaining = field(gauge, key).and_then(|v| v.parse().ok());
    Ok(BatteryStatus { percent, state, plugged_in, temperature_c, seconds_remaining })
}

pub struct SysfsBattery {
    gauge: PathBuf,
    charger: PathBuf,
}

impl SysfsBattery {
    pub fn open() -> io::Result<Self> {
        Self::open_at(GAUGE_DIR, CHARGER_DIR)
    }

    pub fn open_at(gauge: impl Into<PathBuf>, charger: impl Into<PathBuf>) -> io::Result<Self> {
        let battery = Self { gauge: gauge.into(), charger: charger.into() };
        battery.status()?;
        Ok(battery)
    }
}

impl Battery for SysfsBattery {
    fn status(&self) -> io::Result<BatteryStatus> {
        let gauge = fs::read_to_string(self.gauge.join("uevent"))?;
        let charger = fs::read_to_string(self.charger.join("uevent")).ok();
        parse(&gauge, charger.as_deref())
    }

    /// One small sysfs file on the charger; no fuel-gauge (I2C) reads.
    fn plugged_in(&self) -> io::Result<bool> {
        Ok(fs::read_to_string(self.charger.join("online"))?.trim() == "1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed from the dev tablet, 2026-12-10.
    const GAUGE: &str = "DEVTYPE=power_supply\nPOWER_SUPPLY_NAME=max1726x_battery\n\
        POWER_SUPPLY_CAPACITY=42\nPOWER_SUPPLY_CAPACITY_HIRES=41.878\nPOWER_SUPPLY_TEMP=260\n\
        POWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_TIME_TO_EMPTY_AVG=368634\nPOWER_SUPPLY_TIME_TO_FULL_NOW=5878\n";
    const CHARGER: &str = "POWER_SUPPLY_NAME=max77963-charger\nPOWER_SUPPLY_ONLINE=1\n";

    #[test]
    fn parses_device_uevent() {
        let s = parse(GAUGE, Some(CHARGER)).unwrap();
        assert_eq!(s.percent, 42, "CAPACITY must not match CAPACITY_HIRES");
        assert_eq!(s.state, ChargeState::Charging);
        assert!(s.plugged_in);
        assert_eq!(s.temperature_c, Some(26.0));
        assert_eq!(s.seconds_remaining, Some(5878));
    }

    #[test]
    fn discharging_uses_time_to_empty() {
        let gauge = GAUGE.replace("Charging", "Discharging");
        let s = parse(&gauge, Some("POWER_SUPPLY_ONLINE=0\n")).unwrap();
        assert!(!s.plugged_in);
        assert_eq!(s.seconds_remaining, Some(368634));
    }

    #[test]
    fn missing_capacity_is_an_error() {
        assert!(parse("POWER_SUPPLY_STATUS=Full\n", None).is_err());
    }
}
