//! The live connection: a WebSocket each device keeps open (`GET /live`), so
//! the server can tell it things the moment they happen instead of being
//! polled. Today: "your library changed" (sync), and messages between one
//! user's devices. Screen sharing and notifications are meant to come this
//! way too.
//!
//! Messages are JSON text frames with a `type`. From the server:
//! - `{"type": "hello", "user", "device", "rev", "ping"}` first: who you are
//!   signed in as, your connection's device id (its token), the library's
//!   newest change and how often (seconds) the server pings.
//! - `{"type": "sync", "rev", "device"}`: the library changed; `device` did it.
//!   Every connection hears it, its own too: the web UI's tabs share one
//!   token, and one tab's change must reach the others. A syncing device
//!   skips the ones its `hello` says are its own.
//! - `{"type": "message", "from", "to", "body"}`: from another of your
//!   devices (or the web UI); `to` null was for all of them.
//! - `{"type": "resync"}`: events may have been lost; ask for what you need.
//!
//! From a device: `{"type": "send", "to", "body"}` (`to` null: every other
//! device of yours; `body` any JSON up to [`MAX_BODY`] bytes). Anything else
//! is ignored, so a newer device can talk to an older server.
//!
//! Events reach every server process through Postgres `LISTEN`/`NOTIFY`
//! ([`CHANNEL`]): [`publish`] in a transaction is sent when it commits, so a
//! device never hears of a change it can't read yet, and replicas behind a
//! load balancer all hear it. Each process has one listening connection and
//! fans events out to its own sockets ([`Hub`]).
//!
//! Signed in by the web UI's cookie (no `Authorization` header), the
//! connection must come from the server's own pages (`Origin`): a page on
//! another site can open a WebSocket with your cookie otherwise.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::http::header::{AUTHORIZATION, ORIGIN};
use axum::response::Response;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgListener;
use sqlx::{PgExecutor, PgPool};
use tokio::sync::{broadcast, watch};
use uuid::Uuid;

use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::state::AppState;

/// The Postgres channel events go through.
pub const CHANNEL: &str = "nib_live";
/// How often the server pings. A connection silent for three of these is dropped.
pub const PING: Duration = Duration::from_secs(30);
/// Largest `body` a device may send, serialized.
pub const MAX_BODY: usize = 4000;
/// Events held for a slow connection before it gets `resync` instead.
const BUFFER: usize = 64;
/// WebSocket close code: the token was revoked (the device was signed out).
pub const CLOSE_SIGNED_OUT: u16 = 4001;

/// Something for a user's devices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Their library changed: `rev` is the newest change, `device` made it.
    Sync { rev: i64, device: Option<Uuid> },
    /// From one of their devices to another (`to`), or all the others.
    Message { from: Option<Uuid>, to: Option<Uuid>, body: serde_json::Value },
    /// Events may have been lost.
    Resync,
}

impl Event {
    /// Whether the connection of `device` gets it.
    fn for_device(&self, device: Uuid) -> bool {
        match self {
            Event::Sync { .. } => true,
            Event::Message { from, to, .. } => *from != Some(device) && to.is_none_or(|t| t == device),
            Event::Resync => true,
        }
    }
}

/// What goes through [`CHANNEL`]: an event and whose it is.
#[derive(Serialize, Deserialize)]
struct Notice {
    user: Uuid,
    event: Event,
}

/// Send `event` to `user`'s connections on every server process. In a
/// transaction, it goes out when (and if) that commits.
pub async fn publish(db: impl PgExecutor<'_>, user: Uuid, event: Event) -> Result<(), sqlx::Error> {
    let payload = serde_json::to_string(&Notice { user, event }).expect("events serialize");
    // Not `query!`: pg_notify returns void, which the macros can't describe.
    sqlx::query("select pg_notify($1, $2)").bind(CHANNEL).bind(payload).execute(db).await?;
    Ok(())
}

/// This process's live connections, by user, and the listener that feeds them.
pub struct Hub {
    db: PgPool,
    users: Mutex<HashMap<Uuid, broadcast::Sender<Arc<Event>>>>,
    /// True while the listener is listening (set up on the first subscriber).
    listening: watch::Sender<bool>,
    started: std::sync::Once,
}

impl Hub {
    pub fn new(db: PgPool) -> Arc<Self> {
        Arc::new(Hub { db, users: Mutex::default(), listening: watch::channel(false).0, started: std::sync::Once::new() })
    }

    /// Hear `user`'s events from now on. Waits (5 s at most) for the
    /// listener, so nothing published after this returns is missed.
    pub async fn subscribe(self: &Arc<Self>, user: Uuid) -> broadcast::Receiver<Arc<Event>> {
        self.started.call_once(|| {
            tokio::spawn(listen(Arc::downgrade(self), self.db.clone()));
        });
        let rx = self.users.lock().unwrap().entry(user).or_insert_with(|| broadcast::channel(BUFFER).0).subscribe();
        let mut listening = self.listening.subscribe();
        let _ = tokio::time::timeout(Duration::from_secs(5), listening.wait_for(|l| *l)).await;
        rx
    }

    fn deliver(&self, user: Uuid, event: Event) {
        let mut users = self.users.lock().unwrap();
        if let Some(tx) = users.get(&user)
            && tx.send(Arc::new(event)).is_err()
        {
            // Nobody of theirs is connected here any more.
            users.remove(&user);
        }
    }

    fn deliver_all(&self, event: Event) {
        let event = Arc::new(event);
        self.users.lock().unwrap().retain(|_, tx| tx.send(event.clone()).is_ok());
    }
}

/// Listen on [`CHANNEL`] for as long as the hub lives, reconnecting as
/// needed. After a reconnect everyone gets `resync`: what was published
/// meanwhile is lost.
async fn listen(hub: Weak<Hub>, db: PgPool) {
    let mut first = true;
    loop {
        let connected = async {
            let mut listener = PgListener::connect_with(&db).await?;
            listener.listen(CHANNEL).await?;
            Ok::<_, sqlx::Error>(listener)
        };
        let mut listener = match connected.await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("nib-server: live: listening for events: {e}");
                tokio::time::sleep(Duration::from_secs(5)).await;
                if hub.strong_count() == 0 {
                    return;
                }
                continue;
            }
        };
        let Some(h) = hub.upgrade() else { return };
        h.listening.send_replace(true);
        if !std::mem::take(&mut first) {
            h.deliver_all(Event::Resync);
        }
        drop(h);
        loop {
            let received = listener.try_recv().await;
            let Some(hub) = hub.upgrade() else { return };
            match received {
                Ok(Some(n)) => match serde_json::from_str::<Notice>(n.payload()) {
                    Ok(notice) => hub.deliver(notice.user, notice.event),
                    Err(e) => eprintln!("nib-server: live: unreadable event: {e}"),
                },
                // The connection dropped; the next call reconnects.
                Ok(None) => hub.deliver_all(Event::Resync),
                Err(e) => {
                    eprintln!("nib-server: live: {e}");
                    hub.listening.send_replace(false);
                    break;
                }
            }
        }
    }
}

/// What a device sends.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum FromDevice {
    Send { to: Option<Uuid>, body: serde_json::Value },
}

/// The first thing a connection hears.
#[derive(Serialize)]
struct Hello {
    r#type: &'static str,
    user: Uuid,
    device: Uuid,
    rev: i64,
    ping: u64,
}

/// Open the live connection: see the module docs.
pub async fn live(
    State(state): State<AppState>,
    me: CurrentUser,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    if !headers.contains_key(AUTHORIZATION) {
        let origin = headers.get(ORIGIN).and_then(|o| o.to_str().ok()).unwrap_or_default();
        if origin.trim_end_matches('/') != origin_of(&state.public_url) {
            return Err(ApiError::Forbidden);
        }
    }
    let events = state.live.subscribe(me.user.id).await;
    Ok(ws.on_upgrade(move |socket| async move {
        if let Err(e) = connection(state, me, events, socket).await {
            eprintln!("nib-server: live: {e}");
        }
    }))
}

/// `https://host[:port]` of an address.
fn origin_of(url: &str) -> &str {
    let after_scheme = url.find("://").map_or(0, |i| i + 3);
    url[after_scheme..].find('/').map_or(url, |i| &url[..after_scheme + i])
}

async fn connection(
    state: AppState,
    me: CurrentUser,
    mut events: broadcast::Receiver<Arc<Event>>,
    socket: WebSocket,
) -> Result<(), String> {
    let (mut tx, mut rx) = socket.split();
    let (user, device) = (me.user.id, me.token_id);
    let rev = sqlx::query_scalar!("select sync_rev from users where id = $1", user)
        .fetch_one(&state.db)
        .await
        .map_err(|e| e.to_string())?;
    let hello = Hello { r#type: "hello", user, device, rev, ping: PING.as_secs() };
    tx.send(text(&hello)).await.map_err(|e| e.to_string())?;

    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING, PING);
    let mut heard = Instant::now();
    loop {
        tokio::select! {
            event = events.recv() => {
                let event = match event {
                    Ok(e) => e,
                    Err(broadcast::error::RecvError::Lagged(_)) => Arc::new(Event::Resync),
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                };
                if event.for_device(device) {
                    tx.send(text(&*event)).await.map_err(|e| e.to_string())?;
                }
            }
            msg = rx.next() => {
                let msg = match msg {
                    None | Some(Ok(Message::Close(_))) => return Ok(()),
                    Some(Err(e)) => return Err(e.to_string()),
                    Some(Ok(m)) => m,
                };
                heard = Instant::now();
                let Message::Text(text) = msg else { continue };
                match serde_json::from_str::<FromDevice>(&text) {
                    Ok(FromDevice::Send { to, body }) if body.to_string().len() <= MAX_BODY => {
                        let event = Event::Message { from: Some(device), to, body };
                        publish(&state.db, user, event).await.map_err(|e| e.to_string())?;
                    }
                    // Too big, or something this server doesn't know.
                    _ => {}
                }
            }
            _ = ping.tick() => {
                if heard.elapsed() > PING * 3 {
                    return Err("a device stopped answering".into());
                }
                // Signed out meanwhile (from the web): end it.
                let live = sqlx::query_scalar!("select 1 as one from tokens where id = $1", device)
                    .fetch_optional(&state.db)
                    .await
                    .map_err(|e| e.to_string())?;
                if live.is_none() {
                    let close = axum::extract::ws::CloseFrame { code: CLOSE_SIGNED_OUT, reason: "signed out".into() };
                    let _ = tx.send(Message::Close(Some(close))).await;
                    return Ok(());
                }
                tx.send(Message::Ping(Default::default())).await.map_err(|e| e.to_string())?;
            }
        }
    }
}

/// A JSON text frame.
fn text<T: Serialize>(v: &T) -> Message {
    Message::Text(serde_json::to_string(v).expect("live messages serialize").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_go_to_the_right_devices() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let sync = Event::Sync { rev: 3, device: Some(a) };
        assert!(sync.for_device(a) && sync.for_device(b), "browser tabs share a token");
        let all = Event::Message { from: Some(a), to: None, body: serde_json::json!(1) };
        assert!(!all.for_device(a) && all.for_device(b));
        let one = Event::Message { from: Some(a), to: Some(b), body: serde_json::json!(1) };
        assert!(one.for_device(b) && !one.for_device(Uuid::new_v4()));
        assert_eq!(
            serde_json::to_value(&sync).unwrap(),
            serde_json::json!({ "type": "sync", "rev": 3, "device": a })
        );
    }

    #[test]
    fn origins() {
        assert_eq!(origin_of("https://nib.example.com"), "https://nib.example.com");
        assert_eq!(origin_of("http://localhost:3001/x"), "http://localhost:3001");
    }
}
