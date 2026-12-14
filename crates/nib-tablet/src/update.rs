//! Installing a new nib from the server (Settings > About; `update_ui.rs`
//! drives it). The server holds one build, a bundle from
//! `scripts/tablet/build.sh` (see nib-server's `updates.rs`).
//!
//! Installing, on a thread of its own: download the bundle, check its
//! SHA-256, unpack it into a folder beside the running nib, keep a hard link
//! to each file it replaces in `.previous/`, then rename the new files over
//! the old. Renaming works while the old binary runs, and each file is
//! replaced whole. nib then exits with [`RESTART`]: `run-nib.sh` starts the
//! new binary instead of handing the panel back to xochitl, and puts
//! `.previous/` back if the new one dies straight away.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// The build this binary is, as build.sh names it (`0e55c4a 2026-12-14
/// 01:30`): the same as the bundle's `version` file. `None` for a build not
/// made by build.sh (the simulator, `cargo build`).
pub const BUILD: Option<&str> = option_env!("NIB_BUILD");
/// The exit code that asks `run-nib.sh` to start nib again (the update).
pub const RESTART: i32 = 75;
/// Where replaced files are kept, in nib's folder, for `run-nib.sh` to go back to.
pub const PREVIOUS: &str = ".previous";
/// The largest bundle taken (a release bundle is about 15 MB).
const MAX_BUNDLE: usize = 256 << 20;
/// The whole download, at worst (Wi-Fi in a far corner).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// What to install: the build the server described.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub version: String,
    pub sha256: String,
    /// In bytes.
    pub size: u64,
}

impl From<nib_client::types::TabletUpdate> for Wanted {
    fn from(u: nib_client::types::TabletUpdate) -> Self {
        Self { version: u.version, sha256: u.sha256, size: u.size.try_into().unwrap_or(0) }
    }
}

/// The folder nib runs from, where updates go: the running binary's.
pub fn install_dir() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    // Already replaced once: Linux names the old file "<path> (deleted)".
    let exe = exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from).unwrap_or(exe);
    exe.parent().map(Path::to_path_buf).ok_or_else(|| io::Error::other("the binary has no folder"))
}

/// Download `wanted` from `server` as the tablet signed in with `token`, and
/// install it into `dir`. Blocking: run it on a thread of its own.
pub fn download_and_install(server: &str, token: &str, wanted: &Wanted, dir: &Path) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let bundle = runtime.block_on(download(server, token))?;
    let got = hex(&Sha256::digest(&bundle));
    if got != wanted.sha256 {
        return Err("the build on the server changed while downloading: try again".into());
    }
    install(&bundle, dir).map(drop).map_err(|e| format!("installing: {e}"))
}

async fn download(server: &str, token: &str) -> Result<Vec<u8>, String> {
    let client = crate::cloud::http(token, Some(DOWNLOAD_TIMEOUT))?;
    let url = format!("{}/updates/tablet/bundle", crate::cloud::api(server));
    let response = client.get(url).send().await.map_err(|e| format!("can't reach the server: {e}"))?;
    match response.status().as_u16() {
        200 => {}
        401 => return Err("this tablet was signed out: sign in again under Sync & account".into()),
        404 => return Err("the server has no build any more".into()),
        code => return Err(format!("the server answered {code}")),
    }
    if response.content_length().is_some_and(|n| n as usize > MAX_BUNDLE) {
        return Err("the build is too big".into());
    }
    let bytes = response.bytes().await.map_err(|e| format!("downloading: {e}"))?;
    Ok(bytes.to_vec())
}

/// Unpack `bundle` (a .tar.gz of plain files) into `dir`, over what is there,
/// keeping what it replaces in [`PREVIOUS`]. Nothing is replaced unless the
/// whole bundle unpacked and has nib-tablet in it.
pub fn install(bundle: &[u8], dir: &Path) -> io::Result<Vec<String>> {
    // The last update's old files go first: /data is small, and three builds
    // (that, the running one and the new one) don't fit with room to spare.
    let previous = dir.join(PREVIOUS);
    let _ = fs::remove_dir_all(&previous);
    let stage = dir.join(".update");
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage)?;
    let names = match unpack(bundle, &stage) {
        Ok(names) => names,
        Err(e) => {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
    };
    fs::create_dir_all(&previous)?;
    for name in &names {
        let old = dir.join(name);
        if old.exists() {
            // A second name for the old file: it survives the rename below.
            fs::hard_link(&old, previous.join(name)).or_else(|_| fs::copy(&old, previous.join(name)).map(drop))?;
        }
    }
    // nib-tablet last: until it is in place, the old one starts as before.
    let mut order: Vec<&String> = names.iter().filter(|n| *n != "nib-tablet").collect();
    order.extend(names.iter().filter(|n| *n == "nib-tablet"));
    for name in order {
        fs::rename(stage.join(name), dir.join(name))?;
    }
    fs::remove_dir_all(&stage)?;
    Ok(names)
}

/// Unpack into `stage`; the names of the files.
fn unpack(bundle: &[u8], stage: &Path) -> io::Result<Vec<String>> {
    let bad = |what: String| io::Error::new(io::ErrorKind::InvalidData, what);
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bundle));
    let mut names = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let kind = entry.header().entry_type();
        if kind.is_dir() && matches!(path.to_str(), Some("." | "./")) {
            continue;
        }
        let name = path.to_str().map(|s| s.strip_prefix("./").unwrap_or(s)).filter(|s| plain_name(s)).map(str::to_string);
        let name = name.ok_or_else(|| bad(format!("the build has {}: not a plain file name", path.display())))?;
        if !kind.is_file() {
            return Err(bad(format!("{name} in the build isn't a plain file")));
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data)?;
        let file = stage.join(&name);
        fs::write(&file, &data)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = entry.header().mode().unwrap_or(0o644) & 0o777;
            fs::set_permissions(&file, fs::Permissions::from_mode(mode | 0o600))?;
        }
        names.push(name);
    }
    if !names.iter().any(|n| n == "nib-tablet") {
        return Err(bad("the build has no nib-tablet".into()));
    }
    Ok(names)
}

/// A name that stays in the folder: no separators, not `.`, `..` or hidden
/// (nib's own `.previous` and `.update`).
fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\'])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A size for people: "14.2 MB".
pub fn size(bytes: u64) -> String {
    if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / (1 << 20) as f64)
    } else {
        format!("{} kB", bytes.div_ceil(1024))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn bundle(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_cksum();
            tar.append(&header, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nib-update-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn installing_keeps_the_old_files() {
        let dir = temp_dir();
        fs::write(dir.join("nib-tablet"), b"old").unwrap();
        fs::write(dir.join("libquill.so"), b"old lib").unwrap();
        fs::create_dir_all(dir.join("data")).unwrap();
        fs::write(dir.join("data/notes.ink"), b"ink").unwrap();
        let names = install(&bundle(&[("nib-tablet", b"new"), ("version", b"abc"), ("run-nib.sh", b"#!/bin/sh")]), &dir).unwrap();
        assert_eq!(names, ["nib-tablet", "version", "run-nib.sh"]);
        assert_eq!(fs::read(dir.join("nib-tablet")).unwrap(), b"new");
        assert_eq!(fs::read(dir.join("version")).unwrap(), b"abc");
        assert_eq!(fs::read(dir.join(".previous/nib-tablet")).unwrap(), b"old");
        assert!(!dir.join(".previous/version").exists(), "nothing to keep: there was none");
        assert_eq!(fs::read(dir.join("libquill.so")).unwrap(), b"old lib", "not in the bundle: left alone");
        assert_eq!(fs::read(dir.join("data/notes.ink")).unwrap(), b"ink");
        assert!(!dir.join(".update").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_bad_bundle_changes_nothing() {
        let dir = temp_dir();
        fs::write(dir.join("nib-tablet"), b"old").unwrap();
        for bad in [
            bundle(&[("libquill.so", b"x")]),
            bundle(&[("nib-tablet", b"x"), ("../evil", b"x")]),
            bundle(&[("nib-tablet", b"x"), ("data/.account", b"x")]),
            bundle(&[("nib-tablet", b"x"), (".previous", b"x")]),
            b"not gzip".to_vec(),
            {
                let mut cut = bundle(&[("nib-tablet", &[7u8; 8192])]);
                cut.truncate(cut.len() / 2);
                cut
            },
        ] {
            assert!(install(&bad, &dir).is_err());
            assert_eq!(fs::read(dir.join("nib-tablet")).unwrap(), b"old");
            assert!(!dir.join("evil").exists() && !dir.parent().unwrap().join("evil").exists());
            assert!(!dir.join(".update").exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sizes_read_well() {
        assert_eq!(size(14_900_000), "14.2 MB");
        assert_eq!(size(1500), "2 kB");
    }
}
