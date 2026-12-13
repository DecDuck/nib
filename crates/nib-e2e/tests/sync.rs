//! Sync between devices through the real server: two libraries (folders),
//! each with a `nib-sync` engine signed in as a device of the same user, and
//! the push API's rules on their own. Needs Postgres, as `auth.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use nib_client::Client;
use nib_client::types::{EntryKind, MissingBlobsRequest, SyncChange, SyncPushRequest, SyncStatus};
use nib_server::models::Role;
use nib_server::state::AppState;
use nib_server::{auth, router, users};
use nib_sync::{Config, Event, Handle, Status};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

async fn serve(db: PgPool) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{}", listener.local_addr().unwrap(), nib_server::BASE);
    let app = router(AppState::new(db, "https://nib.example.com"));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// A user and a device token for each label.
async fn devices(db: &PgPool, labels: &[&str]) -> (Uuid, Vec<String>) {
    let user = users::create(db, "ada@example.com", "Ada", "correct horse", Role::User).await.unwrap();
    let mut tokens = Vec::new();
    for label in labels {
        tokens.push(auth::issue_token(db, user.id, "device", label, None).await.unwrap());
    }
    (user.id, tokens)
}

fn http(token: &str) -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    reqwest::Client::builder().default_headers(headers).build().unwrap()
}

fn library(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nib-e2e-sync-{tag}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Device {
    root: PathBuf,
    sync: Handle,
    held: nib_sync::Held,
    /// Paths sync said it changed.
    changed: Vec<String>,
    status: Option<Status>,
    messages: Vec<serde_json::Value>,
    signed_out: bool,
}

impl Device {
    fn start(api: &str, token: &str, root: &Path, name: &str) -> Self {
        let held = nib_sync::Held::default();
        let cfg = Config {
            api: api.to_string(),
            http: http(token),
            root: root.to_path_buf(),
            held: held.clone(),
            remove: Config::remove_for_good(),
            device_name: name.to_string(),
        };
        Device {
            root: root.to_path_buf(),
            sync: nib_sync::spawn(cfg),
            held,
            changed: Vec::new(),
            status: None,
            messages: Vec::new(),
            signed_out: false,
        }
    }

    fn write(&self, path: &str, text: &str) {
        let disk = self.root.join(path);
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(disk, text).unwrap();
        self.sync.poke();
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.root.join(path)).ok()
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Status(s) => self.status = Some(s),
            Event::Changed(paths) => self.changed.extend(paths),
            Event::Message { body, .. } => self.messages.push(body),
            Event::SignedOut => self.signed_out = true,
        }
    }

    /// Take events until `until` holds (10 s at most).
    async fn wait(&mut self, what: &str, until: impl Fn(&Device) -> bool) {
        let end = tokio::time::Instant::now() + Duration::from_secs(10);
        while !until(self) {
            let Ok(event) = tokio::time::timeout_at(end, self.sync.event()).await else {
                panic!("timed out waiting for {what}; last status {:?}", self.status);
            };
            let Some(event) = event else {
                panic!("sync stopped waiting for {what}");
            };
            self.take(event);
        }
    }

    /// A whole pass after now: events already queued are from earlier ones.
    async fn synced(&mut self) {
        while let Some(event) = self.sync.try_event() {
            self.take(event);
        }
        self.status = None;
        self.sync.poke();
        self.wait("a pass", |d| matches!(d.status, Some(Status::Synced { .. }))).await;
    }
}

/// Wait (10 s at most) until the server holds `text` at `path`: a device's
/// `Synced` may be from a pass that started before its last write.
async fn on_server(db: &PgPool, path: &str, text: &str) {
    let want = Sha256::digest(text.as_bytes()).to_vec();
    for _ in 0..200 {
        let hash: Option<Option<Vec<u8>>> = sqlx::query_scalar("select hash from sync_entries where path = $1 and not deleted")
            .bind(path)
            .fetch_optional(db)
            .await
            .unwrap();
        if hash.flatten().as_deref() == Some(&want[..]) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{path} never reached the server as {text:?}");
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn libraries_stay_in_step(db: PgPool) {
    let api = serve(db.clone()).await;
    let (_, tokens) = devices(&db, &["Tablet", "Desk"]).await;
    let (ra, rb) = (library("a"), library("b"));

    // A library with files in it before signing in.
    fs::create_dir_all(ra.join("Work/Empty")).unwrap();
    fs::write(ra.join("Work/Notes.ink"), "first").unwrap();
    fs::write(ra.join("manual.pdf"), "%PDF-1").unwrap();
    fs::write(ra.join("manual.pdf.nib"), "notes").unwrap();
    fs::write(ra.join(".settings"), "private=1").unwrap();
    fs::write(ra.join("half.ink.tmp"), "writing").unwrap();
    let mut a = Device::start(&api, &tokens[0], &ra, "Tablet");
    a.wait("A's first pass", |d| matches!(d.status, Some(Status::Synced { .. }))).await;

    // B gets all of it, but hidden and temporary files.
    let mut b = Device::start(&api, &tokens[1], &rb, "Desk");
    b.wait("B to fetch the library", |d| d.read("manual.pdf.nib").is_some() && d.root.join("Work/Empty").is_dir()).await;
    assert_eq!(b.read("Work/Notes.ink").as_deref(), Some("first"));
    assert_eq!(b.read("manual.pdf").as_deref(), Some("%PDF-1"));
    assert!(b.read(".settings").is_none() && b.read("half.ink.tmp").is_none());
    assert!(b.changed.contains(&"Work/Notes.ink".to_string()));

    // An edit on B reaches A through the live connection, unasked.
    b.write("Work/Notes.ink", "second, longer");
    a.wait("the edit to reach A", |d| d.read("Work/Notes.ink").as_deref() == Some("second, longer")).await;

    // Both edit while B is away: B's edit is kept as a copy, A's wins the name.
    drop(b);
    a.write("Work/Notes.ink", "third from A");
    on_server(&db, "Work/Notes.ink", "third from A").await;
    fs::write(rb.join("Work/Notes.ink"), "third from B!").unwrap();
    let mut b = Device::start(&api, &tokens[1], &rb, "Desk");
    let copy = "Work/Notes (Desk copy).ink";
    b.wait("B to settle the conflict", |d| d.read("Work/Notes.ink").as_deref() == Some("third from A")).await;
    assert_eq!(b.read(copy).as_deref(), Some("third from B!"));
    a.wait("the copy to reach A", |d| d.read(copy).is_some()).await;

    // The same for a document's notes: the copy comes with its document.
    drop(b);
    a.write("manual.pdf.nib", "notes from A");
    on_server(&db, "manual.pdf.nib", "notes from A").await;
    fs::write(rb.join("manual.pdf.nib"), "notes from B, longer").unwrap();
    let mut b = Device::start(&api, &tokens[1], &rb, "Desk");
    b.wait("B to settle the notes", |d| d.read("manual.pdf.nib").as_deref() == Some("notes from A")).await;
    assert_eq!(b.read("manual (Desk copy).pdf.nib").as_deref(), Some("notes from B, longer"));
    assert_eq!(b.read("manual (Desk copy).pdf").as_deref(), Some("%PDF-1"));

    // Deletes go everywhere, folders once empty.
    fs::remove_dir_all(ra.join("Work")).unwrap();
    a.sync.poke();
    b.wait("the folder to go from B", |d| !d.root.join("Work").exists()).await;

    // A file open in an app isn't written until it is let go.
    a.write("open.ink", "v1");
    b.wait("open.ink to reach B", |d| d.read("open.ink").is_some()).await;
    b.held.lock().unwrap().insert("open.ink".into());
    a.write("open.ink", "v2 from A");
    on_server(&db, "open.ink", "v2 from A").await;
    b.synced().await;
    assert_eq!(b.read("open.ink").as_deref(), Some("v1"), "held");
    b.held.lock().unwrap().clear();
    b.sync.poke(); // as the tablet does when an app lets go
    b.wait("open.ink once let go", |d| d.read("open.ink").as_deref() == Some("v2 from A")).await;

    // Messages between devices.
    b.sync.send(None, serde_json::json!({ "hello": "from B" }));
    a.wait("B's message", |d| !d.messages.is_empty()).await;
    assert_eq!(a.messages[0], serde_json::json!({ "hello": "from B" }));

    // Signing a device out (from the web) stops it.
    sqlx::query("delete from tokens where label = 'Desk'").execute(&db).await.unwrap();
    b.sync.poke();
    b.wait("B to be signed out", |d| d.signed_out).await;

    for r in [ra, rb] {
        let _ = fs::remove_dir_all(r);
    }
}

fn change(path: &str, hash: Option<String>, base_rev: i64) -> SyncChange {
    let kind = if hash.is_some() { EntryKind::File } else { EntryKind::Folder };
    SyncChange { path: path.into(), kind, hash, size: 0, deleted: false, modified: Utc::now(), base_rev }
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn pushes_never_overwrite_unseen(db: PgPool) {
    let api = serve(db.clone()).await;
    let (_, tokens) = devices(&db, &["Tablet"]).await;
    let http = http(&tokens[0]);
    let client = Client::new_with_client(&api, http.clone());
    let push = |changes: Vec<SyncChange>| {
        let client = client.clone();
        async move { client.sync_push().body(SyncPushRequest { changes }).send().await.unwrap().into_inner().results }
    };
    let hash = |b: &[u8]| Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect::<String>();
    let (one, two) = (hash(b"one"), hash(b"two"));

    // Contents first.
    let r = push(vec![change("a.ink", Some(one.clone()), 0)]).await;
    assert_eq!(r[0].status, SyncStatus::Missing);
    let missing = client.sync_missing_blobs().body(MissingBlobsRequest { hashes: vec![one.clone()] }).send().await.unwrap();
    assert_eq!(missing.into_inner().missing, vec![one.clone()]);
    let put = |h: &str, body: &'static [u8]| http.put(format!("{api}/sync/blobs/{h}")).body(body).send();
    assert_eq!(put(&one, b"not one").await.unwrap().status(), 400, "contents must match the hash");
    assert_eq!(put(&one, b"one").await.unwrap().status(), 204);
    put(&two, b"two").await.unwrap();

    let r = push(vec![change("Work", None, 0), change("Work/a.ink", Some(one.clone()), 0)]).await;
    assert!(r.iter().all(|r| r.status == SyncStatus::Applied));
    let rev = r[1].entry.as_ref().unwrap().rev;
    assert_eq!(rev, 2);

    // A change made to an older version is refused, with what the server has.
    let r = push(vec![change("Work/a.ink", Some(two.clone()), 0)]).await;
    assert_eq!(r[0].status, SyncStatus::Conflict);
    assert_eq!(r[0].entry.as_ref().unwrap().hash.as_deref(), Some(one.as_str()));
    let r = push(vec![change("Work/a.ink", Some(two.clone()), rev)]).await;
    assert_eq!(r[0].status, SyncStatus::Applied);
    // The same change again is fine, whatever it says it was based on.
    assert_eq!(push(vec![change("Work/a.ink", Some(two.clone()), 0)]).await[0].status, SyncStatus::Applied);

    // A folder goes only once empty; paths stay inside the library.
    let mut gone = change("Work", None, 1);
    gone.deleted = true;
    assert_eq!(push(vec![gone]).await[0].status, SyncStatus::Conflict);
    for bad in ["../x.ink", "/x.ink", "a//b.ink"] {
        assert_eq!(push(vec![change(bad, Some(one.clone()), 0)]).await[0].status, SyncStatus::Refused, "{bad}");
    }

    // Changes come back in order, a page at a time, deletes included.
    let all = client.sync_changes().since(0).send().await.unwrap().into_inner();
    let paths: Vec<_> = all.entries.iter().map(|e| (e.path.as_str(), e.rev)).collect();
    assert_eq!(paths, [("Work", 1), ("Work/a.ink", 3)]);
    assert_eq!((all.rev, all.more), (3, false));
    let none = client.sync_changes().since(3).send().await.unwrap().into_inner();
    assert!(none.entries.is_empty() && none.rev == 3);

    // Contents are per user: someone else can't fetch them by hash.
    let other = users::create(&db, "bob@example.com", "Bob", "battery staple", Role::User).await.unwrap();
    let theirs = crate::http(&auth::issue_token(&db, other.id, "device", "Bob's", None).await.unwrap());
    assert_eq!(theirs.get(format!("{api}/sync/blobs/{one}")).send().await.unwrap().status(), 404);
    assert_eq!(http.get(format!("{api}/sync/blobs/{one}")).send().await.unwrap().text().await.unwrap(), "one");
}
