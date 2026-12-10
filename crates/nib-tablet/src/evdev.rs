//! Minimal Linux evdev reader: open a device by name, read events without
//! blocking, query absolute-axis ranges. Mirrors `<linux/input.h>`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::mem::size_of;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const SYN_REPORT: u16 = 0;
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_PRESSURE: u16 = 0x18;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;
pub const KEY_POWER: u16 = 116;
pub const BTN_TOOL_PEN: u16 = 0x140;
pub const BTN_TOOL_RUBBER: u16 = 0x141;
pub const BTN_TOUCH: u16 = 0x14a;

/// `struct input_event` on 64-bit Linux (64-bit `timeval`).
#[repr(C)]
#[derive(Clone, Copy)]
struct RawEvent {
    tv_sec: i64,
    tv_usec: i64,
    kind: u16,
    code: u16,
    value: i32,
}

/// `struct input_absinfo`.
#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

pub struct EvDev {
    file: File,
    pub name: String,
    pub path: String,
}

impl EvDev {
    /// Open the first `/dev/input/eventN` whose name contains `needle`.
    pub fn open_by_name(needle: &str) -> io::Result<Self> {
        for entry in fs::read_dir("/sys/class/input")?.flatten() {
            let node = entry.file_name().to_string_lossy().into_owned();
            if !node.starts_with("event") {
                continue;
            }
            let Ok(name) = fs::read_to_string(entry.path().join("device/name")) else { continue };
            if name.contains(needle) {
                let path = format!("/dev/input/{node}");
                let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&path)?;
                return Ok(Self { file, name: name.trim().to_owned(), path });
            }
        }
        Err(io::Error::new(io::ErrorKind::NotFound, format!("no input device named like {needle:?}")))
    }

    /// `(min, max)` of an absolute axis (`EVIOCGABS`).
    pub fn abs_range(&self, code: u16) -> io::Result<(i32, i32)> {
        // _IOR('E', 0x40 + abs, struct input_absinfo)
        let request = (2u64 << 30) | ((size_of::<AbsInfo>() as u64) << 16) | (u64::from(b'E') << 8) | (0x40 + code as u64);
        let mut info = AbsInfo::default();
        // SAFETY: EVIOCGABS writes exactly one input_absinfo into `info`.
        let rc = unsafe { libc::ioctl(self.file.as_raw_fd(), request as _, &mut info) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((info.minimum, info.maximum))
    }

    /// Append every pending event to `out` without blocking.
    pub fn read_into(&mut self, out: &mut Vec<Event>) -> io::Result<()> {
        const N: usize = 64;
        let mut buf = [0u8; N * size_of::<RawEvent>()];
        loop {
            let n = match self.file.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            let (chunks, _) = buf[..n].as_chunks::<{ size_of::<RawEvent>() }>();
            for chunk in chunks {
                // SAFETY: chunk is exactly one RawEvent of plain integers.
                let raw: RawEvent = unsafe { std::ptr::read_unaligned(chunk.as_ptr().cast()) };
                out.push(Event { kind: raw.kind, code: raw.code, value: raw.value });
            }
        }
    }

    pub fn fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }
}
