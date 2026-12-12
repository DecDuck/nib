//! The device's end of the live connection (nib-server's `live.rs`): a
//! WebSocket, opened as an HTTP upgrade through the caller's `reqwest`
//! client, so it goes through the same TLS setup and sends the same token.

use futures::{SinkExt, StreamExt};
use reqwest::StatusCode;
use reqwest::header::{CONNECTION, SEC_WEBSOCKET_ACCEPT, SEC_WEBSOCKET_KEY, SEC_WEBSOCKET_VERSION, UPGRADE};
use serde::Deserialize;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::client::generate_key;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::{self, Message};
use uuid::Uuid;

use crate::Fail;

/// What the server says.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromServer {
    Hello { user: Uuid, device: Uuid, rev: i64, ping: u64 },
    Sync { rev: i64, device: Option<Uuid> },
    Message { from: Option<Uuid>, to: Option<Uuid>, body: serde_json::Value },
    Resync,
    /// From a newer server.
    #[serde(other)]
    Other,
}

/// The close code the server ends a connection with when the token was revoked.
const CLOSE_SIGNED_OUT: u16 = 4001;

pub struct Live {
    ws: WebSocketStream<reqwest::Upgraded>,
}

impl Live {
    /// Open the connection at `<api>/live`. `Fail::Server` with 404 means a
    /// server too old to have one.
    pub async fn connect(http: &reqwest::Client, api: &str) -> Result<Live, Fail> {
        let key = generate_key();
        let response = http
            .get(format!("{api}/live"))
            .header(CONNECTION, "Upgrade")
            .header(UPGRADE, "websocket")
            .header(SEC_WEBSOCKET_VERSION, "13")
            .header(SEC_WEBSOCKET_KEY, &key)
            .send()
            .await
            .map_err(|e| Fail::Unreachable(e.to_string()))?;
        match response.status() {
            StatusCode::SWITCHING_PROTOCOLS => {}
            StatusCode::UNAUTHORIZED => return Err(Fail::SignedOut),
            s => return Err(Fail::Status(s.as_u16())),
        }
        let accept = response.headers().get(SEC_WEBSOCKET_ACCEPT).and_then(|v| v.to_str().ok()).unwrap_or_default();
        if accept != derive_accept_key(key.as_bytes()) {
            return Err(Fail::Server("the live connection's handshake was wrong".into()));
        }
        let upgraded = response.upgrade().await.map_err(|e| Fail::Unreachable(e.to_string()))?;
        Ok(Live { ws: WebSocketStream::from_raw_socket(upgraded, Role::Client, None).await })
    }

    /// The next message from the server. Pings are answered on the way.
    /// `None`: the connection ended (`Err(SignedOut)` if the token was revoked).
    pub async fn recv(&mut self) -> Result<Option<FromServer>, Fail> {
        while let Some(msg) = self.ws.next().await {
            match msg.map_err(|e| Fail::Unreachable(e.to_string()))? {
                Message::Text(text) => match serde_json::from_str(&text) {
                    Ok(m) => return Ok(Some(m)),
                    Err(e) => eprintln!("nib-sync: unreadable live message: {e}"),
                },
                Message::Close(Some(frame)) if u16::from(frame.code) == CLOSE_SIGNED_OUT => return Err(Fail::SignedOut),
                Message::Close(_) => return Ok(None),
                // tungstenite answers pings itself; the reply goes out with the next flush.
                _ => self.ws.flush().await.map_err(|e| Fail::Unreachable(e.to_string()))?,
            }
        }
        Ok(None)
    }

    /// Send `body` to another of the account's devices (`to`), or all of them.
    pub async fn send(&mut self, to: Option<Uuid>, body: serde_json::Value) -> Result<(), Fail> {
        let msg = serde_json::json!({ "type": "send", "to": to, "body": body });
        self.ws.send(Message::text(msg.to_string())).await.map_err(|e: tungstenite::Error| Fail::Unreachable(e.to_string()))
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_messages_parse() {
        let parse = |s: &str| serde_json::from_str::<FromServer>(s).unwrap();
        let id = Uuid::new_v4();
        assert_eq!(parse(&format!(r#"{{"type":"sync","rev":4,"device":"{id}"}}"#)), FromServer::Sync { rev: 4, device: Some(id) });
        assert_eq!(parse(r#"{"type":"resync"}"#), FromServer::Resync);
        assert_eq!(parse(r#"{"type":"screen","frame":1}"#), FromServer::Other, "newer servers' messages are skipped");
    }
}
