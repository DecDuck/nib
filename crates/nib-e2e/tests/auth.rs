//! Users and tablet sign-in, through the generated client against a real
//! server. Needs Postgres: `docker compose up -d` and `DATABASE_URL` set
//! (each test gets its own database).

use nib_client::Client;
use nib_client::types::{
    ApproveDeviceRequest, CreateDeviceCodeRequest, CreateUserRequest, DeviceStatus, DeviceTokenRequest, InstallRequest,
    LoginRequest, Role,
};
use nib_server::models::Role as ServerRole;
use nib_server::state::AppState;
use nib_server::{router, users};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use sqlx::PgPool;

/// The web UI's address in these tests: the tablet is told to go there.
const PUBLIC_URL: &str = "https://nib.example.com";

/// Serve on a free port; returns the API's base URL.
async fn serve(db: PgPool) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{}", listener.local_addr().unwrap(), nib_server::BASE);
    let app = router(AppState::new(db, PUBLIC_URL));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn signed_in(url: &str, token: &str) -> Client {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    Client::new_with_client(url, reqwest::Client::builder().default_headers(headers).build().unwrap())
}

async fn login(client: &Client, email: &str, password: &str) -> String {
    let req = LoginRequest { email: email.into(), password: password.into(), label: None };
    client.login().body(req).send().await.unwrap().into_inner().token
}

fn status<T: std::fmt::Debug>(r: Result<T, nib_client::Error<()>>) -> u16 {
    r.expect_err("expected an error status").status().map(|s| s.as_u16()).unwrap_or(0)
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn tablet_signs_in_with_a_code(db: PgPool) {
    users::create(&db, "Ada@Example.com", "Ada", "correct horse", ServerRole::User).await.unwrap();
    let url = serve(db).await;
    let tablet = Client::new(&url).unwrap();

    // The tablet asks for a code and starts polling.
    let code = tablet
        .create_device_code()
        .body(CreateDeviceCodeRequest { label: "Paper Pro".into() })
        .send()
        .await
        .unwrap()
        .into_inner();
    assert_eq!(code.user_code.len(), 9, "shown as XXXX-XXXX");
    assert_eq!(code.verification_uri, format!("{PUBLIC_URL}/link"));
    assert_eq!(code.verification_uri_complete, format!("{PUBLIC_URL}/link?code={}", code.user_code));
    let poll = || tablet.device_token().body(DeviceTokenRequest { device_code: code.device_code.clone() }).send();
    assert_eq!(poll().await.unwrap().status, DeviceStatus::Pending);

    // Ada signs in elsewhere (email in any case) and types the code in, also in any case.
    let ada = signed_in(&url, &login(&tablet, "ada@example.com", "correct horse").await);
    let typed = code.user_code.to_lowercase().replace('-', " ");
    let approval = ada.approve_device().body(ApproveDeviceRequest { user_code: typed.clone() }).send().await.unwrap();
    assert_eq!(approval.label, "Paper Pro");
    // A code approves once.
    assert_eq!(status(ada.approve_device().body(ApproveDeviceRequest { user_code: typed }).send().await), 404);

    // The tablet gets its token, once.
    let done = poll().await.unwrap().into_inner();
    assert_eq!(done.status, DeviceStatus::Approved);
    assert_eq!(done.user.unwrap().email, "ada@example.com");
    assert_eq!(status(poll().await), 404);

    let paper = signed_in(&url, &done.token.unwrap());
    assert_eq!(paper.me().send().await.unwrap().name, "Ada");

    // Ada sees the tablet and signs it out.
    let devices = ada.list_devices().send().await.unwrap().into_inner().devices;
    assert_eq!(devices.len(), 1);
    assert!(devices[0].last_used_at.is_some());
    ada.revoke_device().id(devices[0].id).send().await.unwrap();
    assert_eq!(status(paper.me().send().await), 401);
    // Her own session is unaffected.
    assert!(ada.me().send().await.is_ok());
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn only_admins_manage_users(db: PgPool) {
    users::create(&db, "root@example.com", "Root", "admin password", ServerRole::Admin).await.unwrap();
    let url = serve(db).await;
    let anon = Client::new(&url).unwrap();
    let admin = signed_in(&url, &login(&anon, "root@example.com", "admin password").await);

    let bob = admin
        .create_user()
        .body(CreateUserRequest { email: "bob@example.com".into(), name: "Bob".into(), password: "bob password".into(), role: None })
        .send()
        .await
        .unwrap()
        .into_inner();
    assert_eq!(bob.role, Role::User);
    let again = CreateUserRequest { email: "BOB@example.com".into(), name: "Bob".into(), password: "bob password".into(), role: None };
    assert_eq!(status(admin.create_user().body(again).send().await), 409);
    assert_eq!(admin.list_users().send().await.unwrap().users.len(), 2);

    let bob_client = signed_in(&url, &login(&anon, "bob@example.com", "bob password").await);
    assert_eq!(status(bob_client.list_users().send().await), 403);
    assert_eq!(status(anon.list_users().send().await), 401);
    assert_eq!(status(anon.login().body(LoginRequest { email: "bob@example.com".into(), password: "nope".into(), label: None }).send().await), 401);

    // Removing Bob signs him out everywhere; an admin can't remove themselves.
    let root = admin.me().send().await.unwrap().into_inner();
    assert_eq!(status(admin.delete_user().id(root.id).send().await), 409);
    admin.delete_user().id(bob.id).send().await.unwrap();
    assert_eq!(status(bob_client.me().send().await), 401);

    // Signing out revokes the token.
    admin.logout().send().await.unwrap();
    assert_eq!(status(admin.me().send().await), 401);
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn install_link_signs_a_tablet_in_once(db: PgPool) {
    users::create(&db, "ada@example.com", "Ada", "correct horse", ServerRole::User).await.unwrap();
    let url = serve(db).await;
    let anon = Client::new(&url).unwrap();
    let ada = signed_in(&url, &login(&anon, "ada@example.com", "correct horse").await);

    let link = ada.create_install_link().body(InstallRequest { label: Some("Paper Pro".into()) }).send().await.unwrap();
    assert!(link.url.starts_with(&format!("{PUBLIC_URL}/api/install/")));
    assert!(link.command.ends_with("| ssh root@10.11.99.1 sh"));
    assert!(!link.installs_nib, "no bundle configured");

    // Fetch it as the computer would (the test server, not PUBLIC_URL).
    let path = link.url.strip_prefix(&format!("{PUBLIC_URL}/api")).unwrap();
    let script = reqwest::get(format!("{url}{path}")).await.unwrap();
    assert_eq!(script.status(), 200);
    let script = script.text().await.unwrap();
    assert!(script.contains(&format!("server={PUBLIC_URL}
")));
    let token = script.lines().find_map(|l| l.strip_prefix("token=")).unwrap();

    // The token in it is a device on Ada's account.
    assert_eq!(signed_in(&url, token).me().send().await.unwrap().email, "ada@example.com");
    let devices = ada.list_devices().send().await.unwrap().into_inner().devices;
    assert_eq!(devices.iter().map(|d| d.label.as_str()).collect::<Vec<_>>(), ["Paper Pro"]);

    // A link works once.
    let again = reqwest::get(format!("{url}{path}")).await.unwrap();
    assert_eq!(again.status(), 404);
    assert!(again.text().await.unwrap().contains("exit 1"));
    assert_eq!(status(anon.create_install_link().body(InstallRequest { label: None }).send().await), 401);
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn wrong_passwords_are_limited_per_email(db: PgPool) {
    users::create(&db, "ada@example.com", "Ada", "correct horse", ServerRole::User).await.unwrap();
    let url = serve(db).await;
    let anon = Client::new(&url).unwrap();
    let try_login = |password: &str| {
        let req = LoginRequest { email: "ada@example.com".into(), password: password.into(), label: None };
        anon.login().body(req).send()
    };
    for _ in 0..users::MAX_FAILURES {
        assert_eq!(status(try_login("battery staple").await), 401);
    }
    // Now even the right password waits.
    assert_eq!(status(try_login("correct horse").await), 429);
    // Other people are not held up.
    assert_eq!(status(anon.login().body(LoginRequest { email: "bob@example.com".into(), password: "x".into(), label: None }).send().await), 401);
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn web_sessions_use_an_httponly_cookie(db: PgPool) {
    users::create(&db, "ada@example.com", "Ada", "correct horse", ServerRole::User).await.unwrap();
    let url = serve(db).await;
    let http = reqwest::Client::new();

    let res = http
        .post(format!("{url}/session"))
        .json(&serde_json::json!({ "email": "ada@example.com", "password": "correct horse" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let set = res.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(set.starts_with("nib_session=nib_") && set.contains("HttpOnly") && set.contains("SameSite=Lax"), "{set}");
    assert!(set.contains("Secure"), "PUBLIC_URL is https");
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["email"], "ada@example.com");
    assert!(body.get("token").is_none(), "the token stays out of page scripts' reach");
    let cookie = set.split(';').next().unwrap().to_string();

    // Reading needs only the cookie.
    let me = http.get(format!("{url}/me")).header("cookie", &cookie).send().await.unwrap();
    assert_eq!(me.status(), 200);
    // Changing something needs the CSRF header too.
    let approve = |csrf: bool| {
        let mut r = http.post(format!("{url}/devices/approve")).header("cookie", &cookie).json(&serde_json::json!({ "user_code": "BCDF-GHJK" }));
        if csrf {
            r = r.header("x-nib-csrf", "1");
        }
        r.send()
    };
    assert_eq!(approve(false).await.unwrap().status(), 403);
    assert_eq!(approve(true).await.unwrap().status(), 404, "signed in; no such code");

    // Signing out revokes it and clears the cookie.
    let out = http.delete(format!("{url}/session")).header("cookie", &cookie).header("x-nib-csrf", "1").send().await.unwrap();
    assert_eq!(out.status(), 200);
    assert!(out.headers()["set-cookie"].to_str().unwrap().contains("Max-Age=0"));
    let me = http.get(format!("{url}/me")).header("cookie", &cookie).send().await.unwrap();
    assert_eq!(me.status(), 401);
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn passwords_can_be_changed_and_reset(db: PgPool) {
    use nib_client::types::{ChangePasswordRequest, SetPasswordRequest};
    users::create(&db, "admin@example.com", "Admin", "admin password", ServerRole::Admin).await.unwrap();
    let ada = users::create(&db, "ada@example.com", "Ada", "correct horse", ServerRole::User).await.unwrap();
    let url = serve(db).await;
    let anon = Client::new(&url).unwrap();

    // Ada is signed in twice (laptop, phone) and has a tablet.
    let laptop = signed_in(&url, &login(&anon, "ada@example.com", "correct horse").await);
    let phone = signed_in(&url, &login(&anon, "ada@example.com", "correct horse").await);
    let code = anon.create_device_code().body(CreateDeviceCodeRequest { label: "Paper Pro".into() }).send().await.unwrap();
    laptop.approve_device().body(ApproveDeviceRequest { user_code: code.user_code.clone() }).send().await.unwrap();
    let token = anon.device_token().body(DeviceTokenRequest { device_code: code.device_code.clone() }).send().await.unwrap();
    let tablet = signed_in(&url, &token.into_inner().token.unwrap());

    let change = |current: &str, new: &str| {
        laptop
            .change_password()
            .body(ChangePasswordRequest { current_password: current.into(), new_password: new.into() })
            .send()
    };
    assert_eq!(status(change("wrong", "battery staple").await), 400, "needs the current password");
    assert_eq!(status(change("correct horse", "short").await), 400, "and a long enough new one");
    assert_eq!(change("correct horse", "battery staple").await.unwrap().sessions_ended, 1, "the phone");

    // The laptop and tablet stay; the phone is out; only the new password works.
    assert!(laptop.me().send().await.is_ok());
    assert!(tablet.me().send().await.is_ok());
    assert_eq!(status(phone.me().send().await), 401);
    let try_login = |p: &str| anon.login().body(LoginRequest { email: "ada@example.com".into(), password: p.into(), label: None }).send();
    assert_eq!(status(try_login("correct horse").await), 401);
    assert!(try_login("battery staple").await.is_ok());

    // An admin resets it: every password sign-in ends, the tablet stays.
    let admin = signed_in(&url, &login(&anon, "admin@example.com", "admin password").await);
    let set = |id, p: &str| admin.set_password().id(id).body(SetPasswordRequest { new_password: p.into() }).send();
    assert_eq!(set(ada.id, "reset by admin").await.unwrap().sessions_ended, 2);
    assert_eq!(status(laptop.me().send().await), 401);
    assert!(tablet.me().send().await.is_ok());
    assert!(try_login("reset by admin").await.is_ok());
    assert_eq!(status(set(uuid::Uuid::new_v4(), "reset by admin").await), 404);
    // Not for users.
    assert_eq!(status(tablet.set_password().id(ada.id).body(SetPasswordRequest { new_password: "whatever123".into() }).send().await), 403);
}
