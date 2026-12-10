use std::net::SocketAddr;

use nib_server::router;
use nib_server::state::AppState;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() {
    let addr: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_string())
        .parse()
        .expect("invalid BIND_ADDR");

    let app = router(AppState::new());
    let listener = TcpListener::bind(addr)
        .await
        .expect("failed to bind TCP listener");
    eprintln!("nib-server listening on http://{addr} (spec at /openapi.json)");
    axum::serve(listener, app).await.expect("server error");
}
