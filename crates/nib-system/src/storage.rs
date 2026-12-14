//! Disk space: how big the filesystem holding a path is, and how much of it
//! is free (`statvfs`). On the tablet the library lives on the encrypted
//! /home; Settings > Storage shows it.

use std::io;
use std::path::Path;

/// A filesystem's size and free space, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    /// Free for an ordinary user (root's reserve left out).
    pub free: u64,
}

impl Space {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
}

/// The space of the filesystem `path` is on.
#[cfg(unix)]
pub fn disk_space(path: &Path) -> io::Result<Space> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `c` is a valid C string and `stat` a properly sized out-parameter.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let block = stat.f_frsize as u64;
    Ok(Space { total: stat.f_blocks as u64 * block, free: stat.f_bavail as u64 * block })
}

/// Not on this platform (the Windows simulator).
#[cfg(not(unix))]
pub fn disk_space(_path: &Path) -> io::Result<Space> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "disk space is only read on Linux"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn the_temp_dir_has_some_space() {
        let space = disk_space(&std::env::temp_dir()).unwrap();
        assert!(space.total > 0 && space.free <= space.total && space.used() <= space.total);
    }
}
