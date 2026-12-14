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

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn previews_are_drawn_and_named_by_their_contents(db: PgPool) {
    use nib_render::ink::{Pt, StrokeData};
    use nib_render::notebook::{Notebook, Template, encode};
    use nib_render::pixel::Bgrx;
    use reqwest::header::{ETAG, IF_NONE_MATCH};

    let api = serve(db.clone()).await;
    users::create(&db, "ada@example.com", "Ada", "correct horse", Role::User).await.unwrap();
    let login = LoginRequest { email: "ada@example.com".into(), password: "correct horse".into(), label: None };
    let token = Client::new(&api).unwrap().login().body(login).send().await.unwrap().into_inner().token;
    let web = http(&token);
    let upload = |path: &str, body: Vec<u8>| web.put(format!("{api}/files/upload")).query(&[("path", path)]).body(body).send();
    let preview = |path: &str| web.get(format!("{api}/files/preview")).query(&[("path", path)]);

    let red = Bgrx::new(200, 0, 0);
    let pts = (0..=16).map(|i| Pt { x: i as f32 * 100.0, y: 1080.0, r: 20.0 }).collect();
    let stroke = StrokeData { color: red, pts, layer: 0, highlight: false, halo: false };
    upload("Notes.ink", encode(&Notebook::new(Template::Ruled, vec![stroke]))).await.unwrap();
    let first = preview("Notes.ink").send().await.unwrap();
    assert_eq!(first.status(), 200);
    assert_eq!(first.headers()["content-type"], "image/png");
    let etag = first.headers()[ETAG].clone();
    let png = first.bytes().await.unwrap();
    assert!(png.starts_with(b"\x89PNG"), "a PNG");

    // Asked again with its ETag: not drawn or sent again.
    let again = preview("Notes.ink").header(IF_NONE_MATCH, etag.clone()).send().await.unwrap();
    assert_eq!(again.status(), 304);
    // Changed (on a tablet, say): a new name.
    let moved = Client::new_with_client(&api, web.clone());
    moved.move_file().body(MoveRequest { from: "Notes.ink".into(), to: "Old.ink".into() }).send().await.unwrap();
    upload("Notes.ink", encode(&Notebook::default())).await.unwrap();
    let changed = preview("Notes.ink").header(IF_NONE_MATCH, etag.clone()).send().await.unwrap();
    assert_eq!(changed.status(), 200);
    assert_ne!(changed.headers()[ETAG], etag);
    // The moved file is the same contents: the same preview.
    assert_eq!(preview("Old.ink").header(IF_NONE_MATCH, etag).send().await.unwrap().status(), 304);

    // Nothing to draw: not there, not a type with previews, or broken.
    assert_eq!(preview("Missing.ink").send().await.unwrap().status(), 404);
    upload("readme.txt", b"hello".to_vec()).await.unwrap();
    assert_eq!(preview("readme.txt").send().await.unwrap().status(), 404);
    upload("Broken.ink", b"not a notebook".to_vec()).await.unwrap();
    assert_eq!(preview("Broken.ink").send().await.unwrap().status(), 404);
    // Signed out: no previews.
    assert_eq!(reqwest::get(format!("{api}/files/preview?path=Old.ink")).await.unwrap().status(), 401);
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn the_viewer_gets_whole_pages(db: PgPool) {
    use nib_client::types::ViewKind;
    use nib_render::ink::{Pt, StrokeData};
    use nib_render::notebook::{Notebook, Template, encode};
    use nib_render::pixel::Bgrx;
    use reqwest::header::{ETAG, IF_NONE_MATCH};

    let api = serve(db.clone()).await;
    users::create(&db, "ada@example.com", "Ada", "correct horse", Role::User).await.unwrap();
    let login = LoginRequest { email: "ada@example.com".into(), password: "correct horse".into(), label: None };
    let token = Client::new(&api).unwrap().login().body(login).send().await.unwrap().into_inner().token;
    let web = http(&token);
    let client = Client::new_with_client(&api, web.clone());
    let upload = |path: &str, body: Vec<u8>| web.put(format!("{api}/files/upload")).query(&[("path", path)]).body(body).send();
    let page = |path: &str, page: u32, width: u32| {
        web.get(format!("{api}/files/page")).query(&[("path", path), ("page", &page.to_string()), ("width", &width.to_string())])
    };
    // A PNG's size, from its header.
    let size = |png: &[u8]| {
        let be = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap());
        (be(&png[16..20]), be(&png[20..24]))
    };

    // An endless notebook written far down: one page, as tall as the ink.
    let red = Bgrx::new(200, 0, 0);
    let pts = (0..=16).map(|i| Pt { x: i as f32 * 100.0, y: 6000.0, r: 20.0 }).collect();
    let stroke = StrokeData { color: red, pts, layer: 0, highlight: false, halo: false };
    upload("Long.ink", encode(&Notebook::new(Template::Infinite, vec![stroke]))).await.unwrap();
    let view = client.file_view().path("Long.ink").send().await.unwrap().into_inner();
    assert_eq!((view.kind, view.pages), (ViewKind::Notebook, 1));
    assert!(view.aspect > 3.5, "6020 / 1620 tall, got {}", view.aspect);

    // Widths round up to the server's few: 700 is drawn at 800.
    let first = page("Long.ink", 0, 700).send().await.unwrap();
    assert_eq!(first.status(), 200);
    let etag = first.headers()[ETAG].clone();
    let png = first.bytes().await.unwrap();
    let (w, h) = size(&png);
    assert_eq!(w, 800);
    assert!((h as f64 / w as f64 - view.aspect).abs() < 0.05, "the page is the shape the view said");
    assert_eq!(page("Long.ink", 0, 750).header(IF_NONE_MATCH, etag).send().await.unwrap().status(), 304, "the same picture");
    assert_eq!(size(&page("Long.ink", 0, 99999).send().await.unwrap().bytes().await.unwrap()).0, 2000, "at most 2000");

    // No such page, file or kind.
    assert_eq!(page("Long.ink", 1, 800).send().await.unwrap().status(), 404);
    assert_eq!(page("Missing.ink", 0, 800).send().await.unwrap().status(), 404);
    upload("readme.txt", b"hello".to_vec()).await.unwrap();
    assert_eq!(client.file_view().path("readme.txt").send().await.unwrap_err().status().map(|s| s.as_u16()), Some(404));
    assert_eq!(reqwest::get(format!("{api}/files/page?path=Long.ink")).await.unwrap().status(), 401);
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn maps_are_viewed_and_exported(db: PgPool) {
    use nib_client::types::ViewKind;
    use nib_render::map::Map;
    use reqwest::header::CONTENT_DISPOSITION;

    let api = serve(db.clone()).await;
    users::create(&db, "ada@example.com", "Ada", "correct horse", Role::User).await.unwrap();
    let login = LoginRequest { email: "ada@example.com".into(), password: "correct horse".into(), label: None };
    let token = Client::new(&api).unwrap().login().body(login).send().await.unwrap().into_inner().token;
    let web = http(&token);
    let client = Client::new_with_client(&api, web.clone());
    let size = |png: &[u8]| {
        let be = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap());
        (be(&png[16..20]), be(&png[20..24]))
    };
    let mut map = Map::new(9);
    map.paint_land(0.0, 0.0, 300.0, true);
    let file = nib_render::map::encode(&map);
    web.put(format!("{api}/files/upload")).query(&[("path", "Campaign/Westmarch.map")]).body(file).send().await.unwrap();

    // A card, and one page in the viewer.
    let card = web.get(format!("{api}/files/preview")).query(&[("path", "Campaign/Westmarch.map")]).send().await.unwrap();
    assert_eq!(card.status(), 200);
    let view = client.file_view().path("Campaign/Westmarch.map").send().await.unwrap().into_inner();
    assert_eq!((view.kind, view.pages), (ViewKind::Map, 1));

    // Exported whole at 1x and 2x, as a PNG named after it.
    let export = |scale: &str| web.get(format!("{api}/files/export")).query(&[("path", "Campaign/Westmarch.map"), ("scale", scale)]).send();
    let one = export("1").await.unwrap();
    assert_eq!(one.status(), 200);
    assert!(one.headers()[CONTENT_DISPOSITION].to_str().unwrap().contains("Westmarch.png"));
    let (w1, h1) = size(&one.bytes().await.unwrap());
    assert_eq!((w1, h1), nib_render::map::picture_size(&map, 1.0));
    let (w2, _) = size(&export("2").await.unwrap().bytes().await.unwrap());
    assert!(w2.abs_diff(2 * w1) <= 1, "twice as wide: {w2} for {w1}");
    // Other scales and files aren't exported.
    assert_eq!(export("3").await.unwrap().status(), 400);
    web.put(format!("{api}/files/upload")).query(&[("path", "readme.txt")]).body("hello").send().await.unwrap();
    let txt = web.get(format!("{api}/files/export")).query(&[("path", "readme.txt")]).send().await.unwrap();
    assert_eq!(txt.status(), 404);
    assert_eq!(reqwest::get(format!("{api}/files/export?path=Campaign/Westmarch.map")).await.unwrap().status(), 401);
}
