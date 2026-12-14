//! Updating tablets through the server instead of over SSH.
//!
//! The server holds one tablet build: the bundle `scripts/tablet/build.sh`
//! makes (a .tar.gz of nib-tablet, libquill.so, run-nib.sh and a `version`
//! file naming the build). It is read from `NIB_TABLET_BUNDLE` at startup and
//! kept in memory. Install links put it on a new tablet (`install.rs`); a
//! signed-in tablet asks what it is (`GET /updates/tablet`) and, when it isn't
//! the build it runs, downloads it (`GET /updates/tablet/bundle`) from
//! Settings > About and restarts into it.
//!
//! With `NIB_DEV_UPDATES` on, an admin can publish a new build to the running
//! server (`PUT /updates/tablet`, what `scripts/tablet/publish.sh` does). It
//! replaces the file at `NIB_TABLET_BUNDLE` when there is one, so it outlives
//! a restart; without one it lasts until the server stops.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE, ETAG};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use oasgen::oasgen;
use sha2::{Digest, Sha256};

use crate::auth::{Admin, CurrentUser};
use crate::error::ApiError;
use crate::models::TabletUpdate;
use crate::state::AppState;

/// The largest bundle the server takes (a release bundle is about 15 MB).
pub const MAX_BUNDLE: usize = 256 << 20;
/// The file in a bundle that names its build.
pub const VERSION_FILE: &str = "version";
/// The file a bundle must have.
const BINARY: &str = "nib-tablet";

/// The build tablets can install, and whether new ones may be published.
#[derive(Default)]
pub struct Updates {
    /// `NIB_TABLET_BUNDLE`: read at startup, replaced by a published build.
    path: Option<PathBuf>,
    /// `NIB_DEV_UPDATES`: admins may publish builds to the running server.
    pub dev: bool,
    current: RwLock<Option<(TabletUpdate, Bytes)>>,
}

impl Updates {
    pub fn new(path: Option<PathBuf>, dev: bool) -> Self {
        Self { path, dev, current: RwLock::default() }
    }

    /// Read the bundle at `NIB_TABLET_BUNDLE`, if there is one. A missing file
    /// is no build yet (a dev server waiting for its first one); a file that
    /// isn't a bundle is an error.
    pub async fn load(&self) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let bytes = match tokio::fs::read(path).await {
            Ok(b) => Bytes::from(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("reading NIB_TABLET_BUNDLE {}: {e}", path.display())),
        };
        let modified = tokio::fs::metadata(path).await.and_then(|m| m.modified()).map(Into::into).unwrap_or_else(|_| Utc::now());
        let (mut info, bytes) = describe(bytes).await.map_err(|e| format!("NIB_TABLET_BUNDLE {}: {e}", path.display()))?;
        info.published_at = modified;
        *self.current.write().expect("updates lock") = Some((info, bytes));
        Ok(())
    }

    /// What the build is, if there is one.
    pub fn current(&self) -> Option<TabletUpdate> {
        self.current.read().expect("updates lock").as_ref().map(|(info, _)| info.clone())
    }

    /// The build and its bundle, if there is one.
    pub fn bundle(&self) -> Option<(TabletUpdate, Bytes)> {
        self.current.read().expect("updates lock").clone()
    }

    /// Make `bytes` the build: checked, kept at `NIB_TABLET_BUNDLE` if there is
    /// one (atomically), then served.
    pub async fn publish(&self, bytes: Bytes) -> Result<TabletUpdate, ApiError> {
        let (info, bytes) = describe(bytes).await.map_err(ApiError::BadRequest)?;
        if let Some(path) = &self.path {
            write_atomically(path, &bytes)
                .await
                .map_err(|e| ApiError::Internal(format!("writing NIB_TABLET_BUNDLE {}: {e}", path.display())))?;
        }
        *self.current.write().expect("updates lock") = Some((info.clone(), bytes));
        Ok(info)
    }
}

/// The build in `bytes`, checked to be a bundle (off the async workers: it
/// unpacks the whole thing).
async fn describe(bytes: Bytes) -> Result<(TabletUpdate, Bytes), String> {
    tokio::task::spawn_blocking(move || {
        let version = inspect(&bytes)?;
        let sha256 = hex(&Sha256::digest(&bytes));
        let version = version.unwrap_or_else(|| format!("build {}", &sha256[..12]));
        let info = TabletUpdate { version, sha256, size: bytes.len() as u64, published_at: Utc::now() };
        Ok((info, bytes))
    })
    .await
    .map_err(|e| format!("checking the bundle: {e}"))?
}

/// Check that `bundle` is one: a .tar.gz of plain files at its top level, with
/// nib-tablet among them. Returns what its `version` file says, if it has one.
pub fn inspect(bundle: &[u8]) -> Result<Option<String>, String> {
    let not_bundle = |e: std::io::Error| format!("that isn't a tablet bundle (a .tar.gz from build.sh): {e}");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bundle));
    let (mut binary, mut version) = (false, None);
    for entry in archive.entries().map_err(not_bundle)? {
        let mut entry = entry.map_err(not_bundle)?;
        let path = entry.path().map_err(not_bundle)?.into_owned();
        let kind = entry.header().entry_type();
        // `tar -C dir .` puts the folder itself first.
        if kind.is_dir() && matches!(path.to_str(), Some("." | "./")) {
            continue;
        }
        let name = file_name(&path).ok_or_else(|| format!("the bundle has {}: only files at its top level go in one", path.display()))?;
        if !kind.is_file() {
            return Err(format!("{name} in the bundle isn't a plain file"));
        }
        if name == BINARY {
            binary = true;
        } else if name == VERSION_FILE {
            let mut text = String::new();
            entry.read_to_string(&mut text).map_err(not_bundle)?;
            version = text.lines().next().map(str::trim).filter(|v| !v.is_empty()).map(|v| v.chars().take(80).collect());
        }
        // Read through to the end, so a truncated upload shows here.
        std::io::copy(&mut entry, &mut std::io::sink()).map_err(not_bundle)?;
    }
    if !binary {
        return Err(format!("the bundle has no {BINARY}"));
    }
    Ok(version)
}

/// A bundle entry's name, when it is a plain name at the top (`./` allowed).
pub fn file_name(path: &Path) -> Option<&str> {
    let s = path.to_str()?;
    let s = s.strip_prefix("./").unwrap_or(s);
    (!s.is_empty() && s != "." && s != ".." && !s.contains(['/', '\\'])).then_some(s)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

async fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".uploading");
    tokio::fs::write(&tmp, bytes).await?;
    tokio::fs::rename(&tmp, path).await
}

/// The build tablets can install. 404 when the server has none.
#[oasgen(operation_id = "tablet_update", tags("updates"))]
pub async fn tablet_update(State(state): State<AppState>, _me: CurrentUser) -> Result<Json<TabletUpdate>, ApiError> {
    state.updates.current().map(Json).ok_or_else(no_build)
}

/// The build's bundle. Not in the API spec: raw bytes.
pub async fn bundle(State(state): State<AppState>, _me: CurrentUser) -> Result<Response, ApiError> {
    let (info, bytes) = state.updates.bundle().ok_or_else(no_build)?;
    Ok((
        [
            (CONTENT_TYPE, "application/gzip".to_string()),
            (CONTENT_DISPOSITION, "attachment; filename=\"nib-tablet-bundle.tar.gz\"".to_string()),
            (ETAG, format!("\"{}\"", info.sha256)),
        ],
        bytes,
    )
        .into_response())
}

/// Publish a build (the request body is the bundle). Admins only, and only
/// with `NIB_DEV_UPDATES` on. Not in the API spec: raw bytes.
pub async fn publish(State(state): State<AppState>, Admin(admin): Admin, body: Bytes) -> Result<Json<TabletUpdate>, ApiError> {
    if !state.updates.dev {
        return Err(ApiError::NotFound("publishing builds is off on this server: start it with NIB_DEV_UPDATES=1".into()));
    }
    let info = state.updates.publish(body).await?;
    eprintln!("nib-server: {} published tablet build {} ({} bytes)", admin.email, info.version, info.size);
    Ok(Json(info))
}

fn no_build() -> ApiError {
    ApiError::NotFound("this server has no tablet build".into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A bundle of `files` (name, contents), as build.sh makes one.
    pub fn bundle(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            // Raw, so tests can write names `tar` would refuse (`../evil`).
            header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_cksum();
            tar.append(&header, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn bundles_name_their_build() {
        let b = bundle(&[("nib-tablet", b"\x7fELF"), ("version", b"0e55c4a 2026-12-14 01:30\n")]);
        assert_eq!(inspect(&b).unwrap().as_deref(), Some("0e55c4a 2026-12-14 01:30"));
        assert_eq!(inspect(&bundle(&[("./nib-tablet", b"x")])).unwrap(), None);
    }

    #[test]
    fn only_bundles_are_taken() {
        assert!(inspect(b"not gzip").is_err());
        assert!(inspect(&bundle(&[("libquill.so", b"x")])).unwrap_err().contains("no nib-tablet"));
        assert!(inspect(&bundle(&[("nib-tablet", b"x"), ("../evil", b"x")])).unwrap_err().contains("top level"));
        assert!(inspect(&bundle(&[("nib-tablet", b"x"), ("sub/file", b"x")])).is_err());
        let mut cut = bundle(&[("nib-tablet", &[1u8; 4096])]);
        cut.truncate(cut.len() / 2);
        assert!(inspect(&cut).is_err());
    }

    #[tokio::test]
    async fn publishing_replaces_the_bundle_on_disk() {
        let dir = std::env::temp_dir().join(format!("nib-updates-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bundle.tar.gz");
        let updates = Updates::new(Some(path.clone()), true);
        updates.load().await.unwrap();
        assert!(updates.current().is_none(), "no file yet: no build");
        let b = bundle(&[("nib-tablet", b"one"), ("version", b"abc 2026-12-14 01:30")]);
        let info = updates.publish(Bytes::from(b.clone())).await.unwrap();
        assert_eq!(info.version, "abc 2026-12-14 01:30");
        assert_eq!(info.size, b.len() as u64);
        assert_eq!(std::fs::read(&path).unwrap(), b);
        // A restarted server finds it.
        let again = Updates::new(Some(path), false);
        again.load().await.unwrap();
        assert_eq!(again.current().unwrap().sha256, info.sha256);
        assert!(updates.publish(Bytes::from_static(b"junk")).await.is_err());
        assert_eq!(updates.current().unwrap().sha256, info.sha256, "a bad upload leaves the build alone");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
