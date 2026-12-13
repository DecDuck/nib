//! The library from the web (`files.rs`): upload, list, rename, move,
//! delete and download, and a synced device seeing all of it. Needs
//! Postgres, as `auth.rs`.

use std::fs;
use std::time::Duration;

use nib_client::Client;
use nib_client::types::{DeleteRequest, LoginRequest, MoveRequest, NewFolderRequest};
use nib_server::models::Role;
use nib_server::state::AppState;
use nib_server::{auth, router, users};
use nib_sync::{Config, Event, Status};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use sqlx::PgPool;

async fn serve(db: PgPool) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{}", listener.local_addr().unwrap(), nib_server::BASE);
    let app = router(AppState::new(db, "https://nib.example.com"));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn http(token: &str) -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    reqwest::Client::builder().default_headers(headers).build().unwrap()
}

fn status<T: std::fmt::Debug>(r: Result<T, nib_client::Error<()>>) -> u16 {
    r.unwrap_err().status().map(|s| s.as_u16()).unwrap_or(0)
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn the_web_manages_the_library(db: PgPool) {
    let api = serve(db.clone()).await;
    let user = users::create(&db, "ada@example.com", "Ada", "correct horse", Role::User).await.unwrap();
    let login = LoginRequest { email: "ada@example.com".into(), password: "correct horse".into(), label: None };
    let token = Client::new(&api).unwrap().login().body(login).send().await.unwrap().into_inner().token;
    let web = http(&token);
    let client = Client::new_with_client(&api, web.clone());
    let upload = |path: &str, body: &'static str| web.put(format!("{api}/files/upload")).query(&[("path", path)]).body(body).send();

    // A tablet, synced, watching.
    let root = std::env::temp_dir().join(format!("nib-e2e-files-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let device = auth::issue_token(&db, user.id, "device", "Tablet", None).await.unwrap();
    let mut tablet = nib_sync::spawn(Config {
        api: api.clone(),
        http: http(&device),
        root: root.clone(),
        held: Default::default(),
        remove: Config::remove_for_good(),
        device_name: "Tablet".into(),
    });
    let until = async |tablet: &mut nib_sync::Handle, what: &str, f: &dyn Fn() -> bool| {
        let end = tokio::time::Instant::now() + Duration::from_secs(10);
        while !f() {
            match tokio::time::timeout_at(end, tablet.event()).await {
                Ok(Some(Event::Status(Status::Offline { .. }))) => panic!("the tablet can't reach the server"),
                Ok(Some(_)) => {}
                _ => panic!("timed out waiting for {what}"),
            }
        }
    };

    // Folders and uploads, with the tablet's names.
    client.create_folder().body(NewFolderRequest { path: "Books".into() }).send().await.unwrap();
    assert_eq!(status(client.create_folder().body(NewFolderRequest { path: "Books".into() }).send().await), 409);
    assert_eq!(status(client.create_folder().body(NewFolderRequest { path: ".hidden".into() }).send().await), 400);
    assert_eq!(status(client.create_folder().body(NewFolderRequest { path: "Nope/Sub".into() }).send().await), 404);
    let made: serde_json::Value = upload("Books/Manual.pdf", "%PDF-1").await.unwrap().json().await.unwrap();
    assert_eq!(made["path"], "Books/Manual.pdf");
    let again: serde_json::Value = upload("Books/Manual.pdf", "%PDF-2").await.unwrap().json().await.unwrap();
    assert_eq!(again["path"], "Books/Manual 2.pdf", "a taken name gets a number");
    assert_eq!(upload("Nope/x.pdf", "x").await.unwrap().status(), 404);
    until(&mut tablet, "the uploads", &|| root.join("Books/Manual 2.pdf").is_file()).await;
    assert_eq!(fs::read_to_string(root.join("Books/Manual.pdf")).unwrap(), "%PDF-1");

    // The tablet writes notes on one; a rename takes them along.
    fs::write(root.join("Books/Manual.pdf.nib"), "ink").unwrap();
    tablet.poke();
    let has_notes = async || {
        client.list_files().send().await.unwrap().into_inner().entries.iter().any(|e| e.path == "Books/Manual.pdf.nib")
    };
    for _ in 0..100 {
        if has_notes().await {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let moved = client.move_file().body(MoveRequest { from: "Books/Manual.pdf".into(), to: "Books/Guide.pdf".into() }).send().await;
    assert_eq!(moved.unwrap().into_inner().changed, 2, "the file and its notes");
    let taken = client.move_file().body(MoveRequest { from: "Books/Guide.pdf".into(), to: "Books/Manual 2.pdf".into() }).send().await;
    assert_eq!(status(taken), 409);
    let inside = client.move_file().body(MoveRequest { from: "Books".into(), to: "Books/Sub".into() }).send().await;
    assert_eq!(status(inside), 400);
    until(&mut tablet, "the rename", &|| root.join("Books/Guide.pdf.nib").is_file()).await;
    assert!(!root.join("Books/Manual.pdf").exists() && !root.join("Books/Manual.pdf.nib").exists());

    // A folder moves with everything in it.
    client.create_folder().body(NewFolderRequest { path: "Archive".into() }).send().await.unwrap();
    let moved = client.move_file().body(MoveRequest { from: "Books".into(), to: "Archive/Books".into() }).send().await;
    assert_eq!(moved.unwrap().into_inner().changed, 4);
    let list = client.list_files().send().await.unwrap().into_inner();
    let paths: Vec<_> = list.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(paths, ["Archive", "Archive/Books", "Archive/Books/Guide.pdf", "Archive/Books/Guide.pdf.nib", "Archive/Books/Manual 2.pdf"]);
    until(&mut tablet, "the folder move", &|| root.join("Archive/Books/Guide.pdf").is_file() && !root.join("Books").exists()).await;

    // Downloads come named.
    let r = web.get(format!("{api}/files/download")).query(&[("path", "Archive/Books/Guide.pdf")]).send().await.unwrap();
    assert_eq!(r.headers()["content-type"], "application/pdf");
    assert!(r.headers()["content-disposition"].to_str().unwrap().contains("filename=\"Guide.pdf\""));
    assert_eq!(r.text().await.unwrap(), "%PDF-1");
    let gone = web.get(format!("{api}/files/download")).query(&[("path", "Books/Guide.pdf")]).send().await.unwrap();
    assert_eq!(gone.status(), 404);

    // Deleting a folder deletes what's in it, everywhere.
    let deleted = client.delete_files().body(DeleteRequest { paths: vec!["Archive".into(), "Archive/Books".into()] }).send().await;
    assert_eq!(deleted.unwrap().into_inner().changed, 5);
    assert!(client.list_files().send().await.unwrap().into_inner().entries.is_empty());
    until(&mut tablet, "the delete", &|| !root.join("Archive").exists()).await;
    let _ = fs::remove_dir_all(root);
}
