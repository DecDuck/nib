//! Tablet updates through the server (`updates.rs`): an admin publishes a
//! build to a dev server, a tablet sees it and downloads it, and the server
//! keeps it at NIB_TABLET_BUNDLE. Needs Postgres, as `auth.rs`.

use std::sync::Arc;

use nib_client::Client;
use nib_server::models::Role;
use nib_server::state::AppState;
use nib_server::updates::Updates;
use nib_server::{auth, router, users};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

async fn serve(db: PgPool, updates: Updates) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{}", listener.local_addr().unwrap(), nib_server::BASE);
    let mut state = AppState::new(db, "https://nib.example.com");
    state.updates = Arc::new(updates);
    let app = router(state);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn http(token: &str) -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    reqwest::Client::builder().default_headers(headers).build().unwrap()
}

fn bundle(version: &str, binary: &[u8]) -> Vec<u8> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
    for (name, data) in [("nib-tablet", binary), ("version", version.as_bytes())] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, name, data).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn admins_publish_builds_that_tablets_install(db: PgPool) {
    let dir = std::env::temp_dir().join(format!("nib-e2e-updates-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("nib-tablet-bundle.tar.gz");
    let api = serve(db.clone(), Updates::new(Some(path.clone()), true)).await;
    let admin = users::create(&db, "root@example.com", "Root", "correct horse", Role::Admin).await.unwrap();
    let ada = users::create(&db, "ada@example.com", "Ada", "correct horse", Role::User).await.unwrap();
    let admin = http(&auth::issue_token(&db, admin.id, "session", "publish.sh", None).await.unwrap());
    let user = http(&auth::issue_token(&db, ada.id, "session", "laptop", None).await.unwrap());
    let device_token = auth::issue_token(&db, ada.id, "device", "Paper Pro", None).await.unwrap();
    let tablet = Client::new_with_client(&api, http(&device_token));
    let publish = |who: &reqwest::Client, body: Vec<u8>| who.put(format!("{api}/updates/tablet")).body(body).send();

    // Nothing yet.
    let none = tablet.tablet_update().send().await.unwrap_err();
    assert_eq!(none.status().map(|s| s.as_u16()), Some(404));

    // Only admins publish, and only bundles.
    let build = bundle("0e55c4a 2026-12-14 01:30", b"\x7fELF new");
    assert_eq!(publish(&user, build.clone()).await.unwrap().status(), 403);
    assert_eq!(publish(&admin, b"not a bundle".to_vec()).await.unwrap().status(), 400);
    let published = publish(&admin, build.clone()).await.unwrap();
    assert_eq!(published.status(), 200);

    // The tablet sees it, by name, and downloads exactly it.
    let seen = tablet.tablet_update().send().await.unwrap().into_inner();
    assert_eq!(seen.version, "0e55c4a 2026-12-14 01:30");
    assert_eq!(seen.sha256, hex(&Sha256::digest(&build)));
    assert_eq!(seen.size as usize, build.len());
    let tablet_http = http(&device_token);
    let got = tablet_http.get(format!("{api}/updates/tablet/bundle")).send().await.unwrap();
    assert_eq!(got.status(), 200);
    assert_eq!(got.bytes().await.unwrap().as_ref(), build.as_slice());
    assert_eq!(reqwest::get(format!("{api}/updates/tablet/bundle")).await.unwrap().status(), 401, "signed in only");
    assert_eq!(std::fs::read(&path).unwrap(), build, "kept for the next start");

    // A newer one replaces it.
    let newer = bundle("1a2b3c4 2026-12-14 02:10", b"\x7fELF newer");
    assert_eq!(publish(&admin, newer).await.unwrap().status(), 200);
    assert_eq!(tablet.tablet_update().send().await.unwrap().into_inner().version, "1a2b3c4 2026-12-14 02:10");
    std::fs::remove_dir_all(dir).unwrap();
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn publishing_is_off_unless_asked_for(db: PgPool) {
    let api = serve(db.clone(), Updates::new(None, false)).await;
    let admin = users::create(&db, "root@example.com", "Root", "correct horse", Role::Admin).await.unwrap();
    let admin = http(&auth::issue_token(&db, admin.id, "session", "publish.sh", None).await.unwrap());
    let reply = admin.put(format!("{api}/updates/tablet")).body(bundle("x", b"x")).send().await.unwrap();
    assert_eq!(reply.status(), 404);
    assert!(reply.text().await.unwrap().contains("NIB_DEV_UPDATES"));
}
