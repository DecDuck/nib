//! The tablet's account on a nib server: the account file, and the thread
//! that talks to the server.
//!
//! The account file is `.account` in the library root, `key=value` lines:
//! `server` (the web UI's address, e.g. `https://nib.example.com`), `token`
//! (a device token), and the `name` and `email` last seen, so Settings can
//! show them without the network. An install link from the server writes
//! `server` and `token` (see nib-server's `install.rs`).
//!
//! Requests go through `nib-client` on a thread of their own with a
//! single-threaded tokio runtime, so nothing on screen or under the pen ever
//! waits for the network. Two of them:
//! - [`Worker`], for signing in (`cloud_ui.rs`): the UI hands it a [`Job`]
//!   and picks the [`Outcome`] up from a timer. Jobs run one at a time.
//! - `Cloud` (`calls.rs`), for apps.
//!
//! Sync (`sync_ui.rs`, `nib-sync`) runs on a thread of its own too, with a
//! client from [`http`].

use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

pub use nib_client::Client;
use nib_client::types::{CreateDeviceCodeRequest, DeviceCode, DeviceTokenRequest, DeviceTokenResponse, User};

/// The account file in the library root.
pub const FILE: &str = ".account";
/// The server's API, under its address.
const API: &str = "/api";
const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    pub server: String,
    pub token: String,
    pub name: String,
    pub email: String,
}

impl Account {
    /// The account in `path`; empty when there is none (or it can't be read).
    pub fn load(path: &Path) -> Self {
        let mut a = Self::default();
        for line in fs::read_to_string(path).unwrap_or_default().lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim().to_string();
            match key.trim() {
                "server" => a.server = value,
                "token" => a.token = value,
                "name" => a.name = value,
                "email" => a.email = value,
                _ => {}
            }
        }
        a
    }

    /// Write it to `path` (atomically; only this user can read the token).
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let one_line = |s: &str| s.replace(['\n', '\r'], " ");
        let text = format!(
            "server={}\ntoken={}\nname={}\nemail={}\n",
            one_line(&self.server),
            one_line(&self.token),
            one_line(&self.name),
            one_line(&self.email)
        );
        let tmp = path.with_extension("tmp");
        let mut open = fs::OpenOptions::new();
        open.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        io::Write::write_all(&mut open.open(&tmp)?, text.as_bytes())?;
        fs::rename(tmp, path)
    }

    pub fn signed_in(&self) -> bool {
        !self.server.is_empty() && !self.token.is_empty()
    }
}

/// A server address as typed, made whole: `nib.example.com` becomes
/// `https://nib.example.com`; a bare IP address, `localhost` or a `.local`
/// name gets `http://` (servers on a home network rarely have certificates).
/// A trailing `/` or `/api` is dropped. `None` when there is nothing to use.
pub fn normalize_server(typed: &str) -> Option<String> {
    let s = typed.trim().trim_end_matches('/');
    let s = s.strip_suffix(API).unwrap_or(s).trim_end_matches('/');
    if s.is_empty() || s.contains(char::is_whitespace) {
        return None;
    }
    if let Some((scheme, rest)) = s.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        return (matches!(scheme.as_str(), "http" | "https") && !rest.is_empty()).then(|| format!("{scheme}://{rest}"));
    }
    let host = s.split(['/', ':']).next().unwrap_or(s).to_ascii_lowercase();
    let local = host == "localhost" || host.ends_with(".local") || host.parse::<std::net::Ipv4Addr>().is_ok();
    Some(format!("{}://{s}", if local { "http" } else { "https" }))
}

/// The address without its scheme, for showing.
pub fn display_server(server: &str) -> &str {
    server.split_once("://").map_or(server, |(_, rest)| rest)
}

/// What a request came back with, when not what was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// The token was refused: the device was signed out (from the web).
    SignedOut,
    /// The server doesn't know it (an unknown or used-up code).
    NotFound,
    /// No answer: no network, wrong address, server down.
    Unreachable(String),
    /// An answer, but not one nib-server gives.
    Server(String),
}

impl Fail {
    /// What a `nib-client` call's error means for the tablet.
    pub fn from<E: std::fmt::Debug>(e: nib_client::Error<E>) -> Self {
        match e.status().map(|s| s.as_u16()) {
            Some(401) => Fail::SignedOut,
            Some(404) => Fail::NotFound,
            Some(code) => Fail::Server(format!("the server answered {code}")),
            None => match e {
                nib_client::Error::CommunicationError(e) => Fail::Unreachable(e.to_string()),
                nib_client::Error::InvalidResponsePayload(..) => {
                    Fail::Server("that doesn't look like a nib server, or it is an older version".into())
                }
                e => Fail::Server(format!("{e:?}")),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Who the token belongs to (also: is it still valid).
    Me,
    /// Start signing in: get a code to show.
    Start { label: String },
    /// Has the code been confirmed yet?
    Poll { device_code: String },
    /// Revoke the token.
    SignOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub server: String,
    pub token: String,
    pub request: Request,
}

#[derive(Debug)]
pub enum Outcome {
    Me(Result<User, Fail>),
    Code(Result<DeviceCode, Fail>),
    Polled(Result<DeviceTokenResponse, Fail>),
    SignedOut,
}

/// The network thread. Dropping it ends the thread after its current job.
pub struct Worker {
    jobs: Sender<Job>,
    done: Receiver<Outcome>,
}

impl Worker {
    pub fn start() -> Self {
        let (jobs, job_rx) = mpsc::channel::<Job>();
        let (done_tx, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("nib-cloud".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(r) => r,
                    Err(e) => return eprintln!("nib-tablet: no network runtime: {e}"),
                };
                for job in job_rx {
                    if done_tx.send(runtime.block_on(run(job))).is_err() {
                        break;
                    }
                }
            })
            .expect("failed to start the network thread");
        Self { jobs, done }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    /// A finished job's outcome, if one is waiting.
    pub fn try_recv(&self) -> Option<Outcome> {
        self.done.try_recv().ok()
    }
}

async fn run(job: Job) -> Outcome {
    let client = match client(&job.server, &job.token) {
        Ok(c) => c,
        Err(e) => {
            let fail = Fail::Unreachable(e);
            return match job.request {
                Request::Me => Outcome::Me(Err(fail)),
                Request::Start { .. } => Outcome::Code(Err(fail)),
                Request::Poll { .. } => Outcome::Polled(Err(fail)),
                Request::SignOut => Outcome::SignedOut,
            };
        }
    };
    match job.request {
        Request::Me => Outcome::Me(client.me().send().await.map(|r| r.into_inner()).map_err(Fail::from)),
        Request::Start { label } => Outcome::Code(
            client
                .create_device_code()
                .body(CreateDeviceCodeRequest { label })
                .send()
                .await
                .map(|r| r.into_inner())
                .map_err(Fail::from),
        ),
        Request::Poll { device_code } => Outcome::Polled(
            client.device_token().body(DeviceTokenRequest { device_code }).send().await.map(|r| r.into_inner()).map_err(Fail::from),
        ),
        Request::SignOut => {
            // Signed out here whatever the server says; this only tidies its list.
            if let Err(e) = client.logout().send().await {
                eprintln!("nib-tablet: revoking the device token failed: {e}");
            }
            Outcome::SignedOut
        }
    }
}

/// The API's base URL on `server`.
pub fn api(server: &str) -> String {
    format!("{server}{API}")
}

/// A client for `server`'s API, sending `token` if there is one.
pub(crate) fn client(server: &str, token: &str) -> Result<Client, String> {
    Ok(Client::new_with_client(&api(server), http(token, Some(TIMEOUT))?))
}

/// An HTTP client sending `token` if there is one, through rustls. With no
/// `timeout`, a request may last as long as it likes (the live connection).
pub(crate) fn http(token: &str, timeout: Option<Duration>) -> Result<reqwest::Client, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // ring, not aws-lc-rs (rustls's choice, for post-quantum key exchange):
    // aws-lc-rs needs cmake and more to cross-compile for the tablet.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut headers = reqwest::header::HeaderMap::new();
    if !token.is_empty() {
        let value = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")).map_err(|e| e.to_string())?;
        headers.insert(reqwest::header::AUTHORIZATION, value);
    }
    let mut builder = reqwest::Client::builder().tls_backend_preconfigured(tls).default_headers(headers).connect_timeout(TIMEOUT);
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    builder.build().map_err(|e| e.to_string())
}

/// A QR code of `text` as black-on-white pixels with the standard 4-module
/// quiet zone, each module `scale` pixels square: (pixels, side).
pub fn qr(text: &str, scale: usize) -> Option<(Vec<bool>, usize)> {
    let code = qrcode::QrCode::new(text).ok()?;
    let n = code.width();
    let colors = code.to_colors();
    let side = (n + 8) * scale;
    let mut dark = vec![false; side * side];
    for (i, c) in colors.iter().enumerate() {
        if *c != qrcode::Color::Dark {
            continue;
        }
        let (mx, my) = (i % n + 4, i / n + 4);
        for y in my * scale..(my + 1) * scale {
            dark[y * side + mx * scale..y * side + (mx + 1) * scale].fill(true);
        }
    }
    Some((dark, side))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_need_only_the_name() {
        let n = |s| normalize_server(s);
        assert_eq!(n("nib.example.com").as_deref(), Some("https://nib.example.com"));
        assert_eq!(n(" Nib.Example.com/ ").as_deref(), Some("https://Nib.Example.com"));
        assert_eq!(n("nib.example.com/api").as_deref(), Some("https://nib.example.com"));
        assert_eq!(n("192.168.1.20:3001").as_deref(), Some("http://192.168.1.20:3001"));
        assert_eq!(n("localhost:3001").as_deref(), Some("http://localhost:3001"));
        assert_eq!(n("nas.local").as_deref(), Some("http://nas.local"));
        assert_eq!(n("HTTP://10.0.0.2:3001/").as_deref(), Some("http://10.0.0.2:3001"));
        assert_eq!(n("https://nib.example.com:8443").as_deref(), Some("https://nib.example.com:8443"));
        assert_eq!(n(""), None);
        assert_eq!(n("ftp://x"), None);
        assert_eq!(n("two words"), None);
        assert_eq!(display_server("https://nib.example.com"), "nib.example.com");
    }

    #[test]
    fn account_round_trips() {
        let dir = std::env::temp_dir().join(format!("nib-account-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        assert_eq!(Account::load(&path), Account::default());
        let a = Account { server: "https://nib.example.com".into(), token: "nib_x".into(), name: "Ada".into(), email: "a@b".into() };
        a.save(&path).unwrap();
        assert_eq!(Account::load(&path), a);
        assert!(a.signed_in());
        // What an install script writes: just server and token.
        fs::write(&path, "server=http://localhost:3001\ntoken=nib_y\n").unwrap();
        let b = Account::load(&path);
        assert!(b.signed_in() && b.name.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn qr_codes_have_a_quiet_zone() {
        let (px, side) = qr("https://nib.example.com/link?code=BCDF-GHJK", 3).unwrap();
        assert_eq!(px.len(), side * side);
        assert!(px[..side * 12].iter().all(|d| !d), "4 light modules on top");
        // The top-left finder pattern starts right after the quiet zone.
        assert!(px[12 * side + 12]);
    }
}
