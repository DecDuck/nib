//! The Ask brush's server side: models, the per-user choice, and `/ask`
//! streaming a reply from a provider (a fake OpenAI-compatible one here) and
//! keeping the thread. Needs Postgres, as `auth.rs`.

use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::State;
use axum::response::IntoResponse;
use nib_client::Client;
use nib_client::types::{LoginRequest, SetModelRequest};
use nib_server::ai::Ai;
use nib_server::models::Role;
use nib_server::state::AppState;
use nib_server::{router, users};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use sqlx::PgPool;

/// What the fake provider was asked, and whether it should fail.
#[derive(Clone, Default)]
struct Fake {
    requests: Arc<Mutex<Vec<Value>>>,
    fail: Arc<Mutex<bool>>,
}

async fn completions(State(fake): State<Fake>, Json(body): Json<Value>) -> axum::response::Response {
    fake.requests.lock().unwrap().push(body);
    if *fake.fail.lock().unwrap() {
        return (axum::http::StatusCode::TOO_MANY_REQUESTS, "slow down").into_response();
    }
    let chunk = |t: &str| format!("data: {}\n\n", json!({ "choices": [{ "delta": { "content": t } }] }));
    let sse = [chunk("<question>What is"), chunk(" 2+2?</question>\n\nIt's"), chunk(" 4."), "data: [DONE]\n\n".to_string()].concat();
    ([("content-type", "text/event-stream")], sse).into_response()
}

/// A provider on a free port; returns its base URL.
async fn fake_provider(fake: Fake) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/v1/chat/completions", axum::routing::post(completions)).with_state(fake);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

async fn serve(db: PgPool, ai: Ai) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{}", listener.local_addr().unwrap(), nib_server::BASE);
    let mut state = AppState::new(db, "https://nib.example.com");
    state.ai = Arc::new(ai);
    let app = router(state);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

fn config(provider: &str) -> Ai {
    let text = json!({
        "providers": [{ "id": "fake", "kind": "openai", "base_url": provider, "api_key_env": "KEY",
                        "models": [{ "id": "seer", "label": "Seer" }, { "id": "oracle" }] }],
    });
    Ai::parse(&text.to_string(), |_| Some("sk-fake".into())).unwrap()
}

async fn sign_in(url: &str) -> (Client, reqwest::Client) {
    let client = Client::new(url).unwrap();
    let req = LoginRequest { email: "ada@example.com".into(), password: "correct horse".into(), label: None };
    let token = client.login().body(req).send().await.unwrap().into_inner().token;
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {token}")).unwrap());
    let http = reqwest::Client::builder().default_headers(headers).build().unwrap();
    (Client::new_with_client(url, http.clone()), http)
}

/// A 1x1 PNG, base64.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";

/// Ask, and read the whole streamed answer: its lines.
async fn ask(http: &reqwest::Client, url: &str, thread: &str) -> (u16, Vec<Value>) {
    let body = json!({ "thread": thread, "document": "Physics", "page": null, "image": PNG });
    let response = http.post(format!("{url}/ask")).json(&body).send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect())
}

fn reply(lines: &[Value]) -> String {
    lines.iter().filter_map(|l| l["text"].as_str()).collect()
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn questions_are_answered_and_kept_per_thread(db: PgPool) {
    users::create(&db, "ada@example.com", "Ada", "correct horse", Role::User).await.unwrap();
    let fake = Fake::default();
    let url = serve(db.clone(), config(&fake_provider(fake.clone()).await)).await;
    let (client, http) = sign_in(&url).await;

    // The models, and picking one.
    let models = client.ai_models().send().await.unwrap().into_inner();
    let ids: Vec<&str> = models.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["fake/seer", "fake/oracle"]);
    assert_eq!((models.default.as_deref(), models.selected.as_deref()), (Some("fake/seer"), None));
    let bad = client.set_model().body(SetModelRequest { model: Some("fake/nope".into()) }).send().await;
    assert_eq!(bad.unwrap_err().status().map(|s| s.as_u16()), Some(400));
    let picked = client.set_model().body(SetModelRequest { model: Some("fake/oracle".into()) }).send().await.unwrap();
    assert_eq!(picked.into_inner().selected.as_deref(), Some("fake/oracle"));

    // Ask: the reading of the question isn't sent on, the reply is.
    let thread = "6f1c1d1e-0000-4000-8000-000000000001";
    let (status, lines) = ask(&http, &url, thread).await;
    assert_eq!(status, 200);
    assert_eq!(reply(&lines), "It's 4.");
    assert_eq!(lines.last().unwrap()["done"], true);
    {
        let requests = fake.requests.lock().unwrap();
        let first = &requests[0];
        assert_eq!(first["model"], "oracle", "the user's pick");
        assert_eq!(first["stream"], true);
        let content = &first["messages"].as_array().unwrap().last().unwrap()["content"];
        assert_eq!(content[0]["image_url"]["url"], format!("data:image/png;base64,{PNG}"));
        assert!(content[1]["text"].as_str().unwrap().contains("\"Physics\""));
    }

    // Asked again in the same thread, the model sees the first exchange.
    let (_, lines) = ask(&http, &url, thread).await;
    assert_eq!(reply(&lines), "It's 4.");
    {
        let requests = fake.requests.lock().unwrap();
        let messages = requests[1]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4, "system, the earlier question and reply, the new question");
        assert_eq!(messages[2]["content"], "<question>What is 2+2?</question>\nIt's 4.");
    }
    // Another thread starts afresh.
    ask(&http, &url, "6f1c1d1e-0000-4000-8000-000000000002").await;
    assert_eq!(fake.requests.lock().unwrap()[2]["messages"].as_array().unwrap().len(), 2);

    let kept: Vec<(String, String, String)> =
        sqlx::query_as("select question, reply, model from ask_exchanges order by created_at").fetch_all(&db).await.unwrap();
    assert_eq!(kept.len(), 3);
    assert_eq!(kept[0], ("What is 2+2?".into(), "It's 4.".into(), "fake/oracle".into()));

    // A provider failing ends the stream with an error, and nothing is kept.
    *fake.fail.lock().unwrap() = true;
    let (status, lines) = ask(&http, &url, thread).await;
    assert_eq!(status, 200);
    assert!(lines.last().unwrap()["error"].as_str().unwrap().contains("429"));
    let count: i64 = sqlx::query_scalar("select count(*) from ask_exchanges").fetch_one(&db).await.unwrap();
    assert_eq!(count, 3);

    // Not an image, or not signed in: refused before any model is asked.
    let body = json!({ "thread": thread, "document": "x", "page": 1, "image": "aGVsbG8=" });
    assert_eq!(http.post(format!("{url}/ask")).json(&body).send().await.unwrap().status().as_u16(), 400);
    let anonymous = reqwest::Client::new().post(format!("{url}/ask")).json(&body).send().await.unwrap();
    assert_eq!(anonymous.status().as_u16(), 401);
}

#[sqlx::test(migrator = "nib_server::MIGRATOR")]
async fn without_models_asking_is_refused(db: PgPool) {
    users::create(&db, "ada@example.com", "Ada", "correct horse", Role::User).await.unwrap();
    let url = serve(db, Ai::default()).await;
    let (client, http) = sign_in(&url).await;
    let models = client.ai_models().send().await.unwrap().into_inner();
    assert!(models.models.is_empty() && models.default.is_none());
    let (status, _) = ask(&http, &url, "6f1c1d1e-0000-4000-8000-000000000001").await;
    assert_eq!(status, 409);
}
