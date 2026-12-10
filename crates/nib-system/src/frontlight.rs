//! `/sys/class/backlight/rm_frontlight`: raw 0..=max_brightness (2047 on the
//! Paper Pro). The driver reports a non-linear scale, so percentages go
//! through a square curve: low settings get fine steps. Tune by eye.

use std::fs;
use std::io;
use std::path::PathBuf;

use crate::Frontlight;

pub const DEVICE_DIR: &str = "/sys/class/backlight/rm_frontlight";

pub struct SysfsFrontlight {
    dir: PathBuf,
    max: u32,
}

fn read_u32(path: PathBuf) -> io::Result<u32> {
    let text = fs::read_to_string(&path)?;
    text.trim().parse().map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {e}", path.display())))
}

/// Perceptual percent → raw brightness. Any non-zero percent stays lit.
pub fn to_raw(percent: u8, max: u32) -> u32 {
    if percent == 0 {
        return 0;
    }
    let p = f64::from(percent.min(100)) / 100.0;
    ((p * p * f64::from(max)).round() as u32).max(1)
}

/// Raw brightness → nearest perceptual percent.
pub fn to_percent(raw: u32, max: u32) -> u8 {
    let r = f64::from(raw.min(max)) / f64::from(max.max(1));
    (r.sqrt() * 100.0).round() as u8
}

impl SysfsFrontlight {
    /// The Paper Pro's frontlight.
    pub fn open() -> io::Result<Self> {
        Self::open_at(DEVICE_DIR)
    }

    /// A backlight device directory containing `brightness` and `max_brightness`.
    pub fn open_at(dir: impl Into<PathBuf>) -> io::Result<Self> {
        let dir = dir.into();
        let max = read_u32(dir.join("max_brightness"))?;
        Ok(Self { dir, max })
    }
}

impl Frontlight for SysfsFrontlight {
    fn percent(&self) -> io::Result<u8> {
        Ok(to_percent(read_u32(self.dir.join("brightness"))?, self.max))
    }

    fn set_percent(&mut self, percent: u8) -> io::Result<()> {
        fs::write(self.dir.join("brightness"), to_raw(percent, self.max).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_device(brightness: u32) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nib-frontlight-{}-{brightness}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("max_brightness"), "2047\n").unwrap();
        fs::write(dir.join("brightness"), format!("{brightness}\n")).unwrap();
        dir
    }

    #[test]
    fn curve_round_trips_and_hits_ends() {
        assert_eq!(to_raw(0, 2047), 0);
        assert_eq!(to_raw(100, 2047), 2047);
        assert_eq!(to_raw(50, 2047), 512);
        assert!(to_raw(1, 2047) > 0, "1% must not switch the light off");
        for p in 1..=100u8 {
            assert!(to_raw(p, 2047) >= to_raw(p - 1, 2047), "monotonic");
        }
        for p in 10..=100 {
            assert_eq!(to_percent(to_raw(p, 2047), 2047), p);
        }
    }

    #[test]
    fn reads_and_writes_sysfs() {
        let dir = temp_device(1734);
        let mut light = SysfsFrontlight::open_at(&dir).unwrap();
        assert_eq!(light.percent().unwrap(), 92);
        light.set_percent(30).unwrap();
        assert_eq!(fs::read_to_string(dir.join("brightness")).unwrap(), "184");
        fs::remove_dir_all(dir).unwrap();
    }
}
