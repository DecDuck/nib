//! Keeps a library folder in step with a nib server (nib-server's `sync.rs`)
//! and keeps the live connection to it open (its `live.rs`).
//!
//! [`spawn`] (on a tokio runtime) or [`start_thread`] (a thread of its own)
//! runs it; the [`Handle`] pokes it, sends messages and hands back
//! [`Event`]s. It runs two tasks:
//! - the connection: keeps the live WebSocket open, reconnecting with
//!   backoff, and passes the server's news on. A server too old to have one
//!   (404) is polled instead.
//! - the syncer: runs a pass (`engine.rs`) when the server says the library
//!   changed, when the connection (re)opens, when poked (a file was saved),
//!   when a cheap scan every [`LOCAL_CHECK`] finds a change, and every
//!   [`FULL_CHECK`] in case a message was lost.
//!
//! What is synced: everything under the root but hidden names (a leading
//! dot: the manifest, Trash, settings and account) and `*.tmp` files.

mod engine;
pub mod live;
pub mod local;

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::sync::mpsc;
use uuid::Uuid;

use crate::engine::Engine;
use crate::live::{FromServer, Live};

/// How often the library is scanned for changes nobody poked about.
pub const LOCAL_CHECK: Duration = Duration::from_secs(20);
/// How often a full pass runs anyway (a live message may have been lost).
pub const FULL_CHECK: Duration = Duration::from_secs(600);
/// How often a server without the live connection is asked for changes.
const POLL: Duration = Duration::from_secs(60);
/// Longest wait between attempts to reach the server.
const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// Retries right after a pass that left something to settle.
const AGAIN: usize = 3;

/// Paths an app has open: sync doesn't write them until they're let go.
pub type Held = Arc<Mutex<BTreeSet<String>>>;
/// Removes a library path deleted on another device (the tablet moves it to
/// its Trash).
pub type Remove = Box<dyn Fn(&Path, &str) -> io::Result<()> + Send + Sync>;

pub struct Config {
    /// The API's base, e.g. `https://nib.example.com/api`.
    pub api: String,
    /// Sends the device token on every request. Give it no overall timeout
    /// (the live connection stays open); requests set their own.
    pub http: reqwest::Client,
    /// The library folder.
    pub root: PathBuf,
    pub held: Held,
    pub remove: Remove,
    /// Names conflicted copies: `Notebook (Paper Pro copy).ink`.
    pub device_name: String,
}

impl Config {
    /// Deleting removes for good.
    pub fn remove_for_good() -> Remove {
        Box::new(|root, path| {
            let disk = local::on_disk(root, path);
            if disk.is_dir() { std::fs::remove_dir_all(disk) } else { std::fs::remove_file(disk) }
        })
    }
}

/// Why something didn't work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// The token was refused: the device was signed out.
    SignedOut,
    /// No answer: no network, server down.
    Unreachable(String),
    /// An answer with this HTTP status.
    Status(u16),
    /// An answer that makes no sense.
    Server(String),
    /// The library folder: a file that can't be read or written.
    Local(String),
    /// A file changed while it was being synced: next pass.
    Changed(String),
}

impl<E: std::fmt::Debug> From<nib_client::Error<E>> for Fail {
    fn from(e: nib_client::Error<E>) -> Self {
        match e.status().map(|s| s.as_u16()) {
            Some(401) => Fail::SignedOut,
            Some(s) => Fail::Status(s),
            None => match e {
                nib_client::Error::CommunicationError(e) => Fail::Unreachable(e.to_string()),
                e => Fail::Server(format!("{e:?}")),
            },
        }
    }
}

/// Where sync is at, for showing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Reaching the server.
    Connecting,
    /// Moving files: about this many are left.
    Syncing(usize),
    /// In step (at this time). `failed` paths couldn't be synced and are
    /// tried again on the next pass.
    Synced { at: SystemTime, failed: usize },
    /// The server can't be reached; trying again. When it last synced.
    Offline { last: Option<SystemTime> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Status(Status),
    /// Library paths sync wrote, removed or moved aside: lists need
    /// refilling, and an app holding one of them (not open) must read it again.
    Changed(Vec<String>),
    /// The token was refused. Sync has stopped.
    SignedOut,
    /// From another of the account's devices.
    Message { from: Option<Uuid>, body: serde_json::Value },
}

enum Command {
    Poke,
    Send { to: Option<Uuid>, body: serde_json::Value },
}

/// A running sync. Dropping it stops it.
pub struct Handle {
    commands: mpsc::UnboundedSender<Command>,
    events: mpsc::UnboundedReceiver<Event>,
}

impl Handle {
    /// The library may have changed (a file was saved, an app let one go):
    /// sync now rather than at the next scan.
    pub fn poke(&self) {
        let _ = self.commands.send(Command::Poke);
    }

    /// Send `body` to another of the account's devices, or all of them. Lost
    /// while there is no live connection.
    pub fn send(&self, to: Option<Uuid>, body: serde_json::Value) {
        let _ = self.commands.send(Command::Send { to, body });
    }

    /// The next event, if one is waiting.
    pub fn try_event(&mut self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    /// The next event (`None` once sync has stopped).
    pub async fn event(&mut self) -> Option<Event> {
        self.events.recv().await
    }
}

/// Run sync on the current tokio runtime.
pub fn spawn(cfg: Config) -> Handle {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (event_tx, events) = mpsc::unbounded_channel();
    tokio::spawn(run(cfg, command_rx, event_tx));
    Handle { commands, events }
}

/// Run sync on a thread of its own ("nib-sync"), with a single-threaded
/// runtime: nothing on the caller's side ever waits for it.
pub fn start_thread(cfg: Config) -> Handle {
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (event_tx, events) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("nib-sync".into())
        .spawn(move || match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt.block_on(run(cfg, command_rx, event_tx)),
            Err(e) => eprintln!("nib-sync: no runtime: {e}"),
        })
        .expect("failed to start the sync thread");
    Handle { commands, events }
}

/// Why the syncer should run a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// The connection opened, or the server said something changed.
    Remote,
    Poke,
    /// The connection can't be opened: check now and then by asking.
    Poll(bool),
}

async fn run(cfg: Config, mut commands: mpsc::UnboundedReceiver<Command>, events: mpsc::UnboundedSender<Event>) {
    let http = cfg.http.clone();
    let api = cfg.api.clone();
    let (trigger, triggers) = mpsc::unbounded_channel();
    let syncer = tokio::spawn(syncer(Engine::new(cfg), triggers, events.clone()));
    let status = |s| {
        let _ = events.send(Event::Status(s));
    };
    status(Status::Connecting);
    let mut backoff = Duration::from_secs(1);
    'connect: loop {
        if syncer.is_finished() {
            return; // Signed out.
        }
        let mut live = match Live::connect(&http, &api).await {
            Ok(live) => live,
            Err(Fail::SignedOut) => {
                let _ = events.send(Event::SignedOut);
                syncer.abort();
                return;
            }
            Err(e) => {
                // The server answered (an older one without the live
                // connection, a proxy that won't, a restart): ask it for
                // changes now and then meanwhile. No answer: the syncer
                // says so when it next tries.
                let reachable = matches!(e, Fail::Status(_));
                let _ = trigger.send(Trigger::Poll(reachable));
                let wait = if e == Fail::Status(404) { MAX_BACKOFF } else { backoff };
                eprintln!("nib-sync: live connection: {e:?}; trying again in {}s", wait.as_secs());
                let wait = tokio::time::sleep(wait);
                tokio::pin!(wait);
                backoff = (backoff * 2).min(MAX_BACKOFF);
                loop {
                    tokio::select! {
                        _ = &mut wait => continue 'connect,
                        command = commands.recv() => match command {
                            None => { syncer.abort(); return; }
                            // A save: worth trying to sync (and connect) now.
                            Some(Command::Poke) => { let _ = trigger.send(Trigger::Poke); continue 'connect; }
                            Some(Command::Send { .. }) => {}
                        },
                    }
                }
            }
        };
        backoff = Duration::from_secs(1);
        let mut silence = Duration::from_secs(90);
        // This connection's device id: its own changes need no pass.
        let mut me = None;
        loop {
            tokio::select! {
                msg = tokio::time::timeout(silence, live.recv()) => match msg {
                    Ok(Ok(Some(FromServer::Hello { ping, device, .. }))) => {
                        silence = Duration::from_secs(ping.max(5) * 3);
                        me = Some(device);
                        let _ = trigger.send(Trigger::Remote);
                    }
                    Ok(Ok(Some(FromServer::Sync { device, .. }))) => {
                        if device.is_none() || device != me {
                            let _ = trigger.send(Trigger::Remote);
                        }
                    }
                    Ok(Ok(Some(FromServer::Resync))) => {
                        let _ = trigger.send(Trigger::Remote);
                    }
                    Ok(Ok(Some(FromServer::Message { from, body, .. }))) => {
                        let _ = events.send(Event::Message { from, body });
                    }
                    Ok(Ok(Some(FromServer::Other))) => {}
                    Ok(Err(Fail::SignedOut)) => {
                        let _ = events.send(Event::SignedOut);
                        syncer.abort();
                        return;
                    }
                    // Closed, broken, or silent too long: open another.
                    Ok(Ok(None)) | Ok(Err(_)) | Err(_) => continue 'connect,
                },
                command = commands.recv() => match command {
                    None => {
                        syncer.abort();
                        live.close().await;
                        return;
                    }
                    Some(Command::Poke) => { let _ = trigger.send(Trigger::Poke); }
                    Some(Command::Send { to, body }) => {
                        if live.send(to, body).await.is_err() {
                            continue 'connect;
                        }
                    }
                },
            }
        }
    }
}

/// Runs passes: see the module docs.
async fn syncer(mut engine: Engine, mut triggers: mpsc::UnboundedReceiver<Trigger>, events: mpsc::UnboundedSender<Event>) {
    let status = |s| {
        let _ = events.send(Event::Status(s));
    };
    let mut last: Option<SystemTime> = None;
    let mut account_checked = false;
    // Polling instead of hearing from the server (no live connection).
    let mut polling = false;
    // The connection opening starts the first pass.
    let every = |d| tokio::time::interval_at(tokio::time::Instant::now() + d, d);
    let (mut local, mut full, mut poll) = (every(LOCAL_CHECK), every(FULL_CHECK), every(POLL));
    loop {
        let run = tokio::select! {
            t = triggers.recv() => match t {
                None => return,
                Some(Trigger::Poll(reachable)) => { polling = reachable; reachable }
                Some(Trigger::Remote) => { polling = false; true }
                Some(Trigger::Poke) => true,
            },
            _ = local.tick() => engine.local_changes(),
            _ = full.tick() => true,
            _ = poll.tick() => polling,
        };
        // Several at once make one pass.
        while triggers.try_recv().is_ok() {}
        if !run {
            continue;
        }
        let mut result = Ok(());
        for _ in 0..AGAIN {
            if !account_checked {
                result = engine.check_account().await;
                if result.is_err() {
                    break;
                }
                account_checked = true;
            }
            status(Status::Syncing(0));
            let pass = engine.pass(&|left| status(Status::Syncing(left))).await;
            match pass {
                Ok(out) => {
                    for (path, why) in &out.failed {
                        eprintln!("nib-sync: {path}: {why}");
                    }
                    if !out.changed.is_empty() {
                        let _ = events.send(Event::Changed(out.changed.into_iter().collect()));
                    }
                    last = Some(SystemTime::now());
                    status(Status::Synced { at: last.unwrap(), failed: out.failed.len() });
                    result = Ok(());
                    if !out.again {
                        break;
                    }
                }
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        match result {
            Ok(()) => {}
            Err(Fail::SignedOut) => {
                let _ = events.send(Event::SignedOut);
                return;
            }
            Err(Fail::Unreachable(why)) => {
                eprintln!("nib-sync: {why}");
                status(Status::Offline { last });
            }
            Err(e) => {
                eprintln!("nib-sync: pass failed: {e:?}");
                status(Status::Offline { last });
            }
        }
    }
}
