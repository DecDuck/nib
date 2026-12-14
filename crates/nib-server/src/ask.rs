//! The notebook's Ask brush: a question written by hand is sent as a picture
//! of the page, and the reply is streamed back to be written on it.
//!
//! Each notebook or document is a thread (its id is kept in the file): the
//! model sees the questions and replies before this one, as text. It reads
//! the new question off the image itself, writing its reading first between
//! `<question>` tags; that part is kept for the thread, not sent to the
//! tablet.
//!
//! With an Outline wiki set up (`outline.rs`), the model can also look things
//! up in it.
//!
//! `POST /ask` is not in the OpenAPI spec (the generated client can't read a
//! stream): it takes [`AskRequest`] and answers `application/x-ndjson`, one
//! object per line: `{"text": "..."}` as the reply comes, then `{"done":
//! true}` or `{"error": "..."}`.

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use oasgen::oasgen;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::ai::{Message, Part, Role, Said};
use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::models::{AiModels, SetModelRequest};
use crate::state::AppState;

/// Earlier exchanges in a thread the model is shown.
const HISTORY: i64 = 20;
/// Largest page image taken (base64).
pub const MAX_IMAGE: usize = 12 << 20;

const SYSTEM: &str = "\
You are a conversational assistant inside nib, a notebook app on an e-ink tablet. The person writes to you by hand \
on a page, and your reply is written back onto the page in handwriting, under their question.

Each new message comes with an image of the page as the person sees it. Their new question is the handwriting \
inside the red box. The rest of the page is context you can draw on: their notes, a page of a document they are \
reading, earlier questions and replies.

Start every reply with your reading of the handwritten question between <question> and </question>, as written. \
Then answer it.

Your answer is shown as handwriting, so write plain text in short paragraphs: no Markdown, headings, bullet \
symbols, tables, code blocks or emoji, only characters found on a keyboard. Keep it short, a few sentences, unless \
the question asks for more; they can always ask a follow-up. If you can't read the question, say so briefly and \
ask them to write it again.";

const LOOKUP: &str = "\n\n\
The person keeps notes in a wiki (Outline). When the question may be answered there (people, places, events, \
plans, anything they would have written down), look it up first with search_notes and read_note, and answer from \
what the notes say, naming the documents you used. Use the tools before writing anything but the <question> part.";

#[derive(Debug, Deserialize)]
pub struct AskRequest {
    /// The notebook's or document's thread id.
    pub thread: Uuid,
    /// Its name, for context.
    pub document: String,
    /// The page (documents), from 0.
    pub page: Option<i32>,
    /// The page as a PNG, base64, the question boxed in red.
    pub image: String,
}

pub(crate) async fn chosen(state: &AppState, user: Uuid) -> Result<Option<String>, ApiError> {
    Ok(sqlx::query_scalar!("select ai_model from users where id = $1", user).fetch_one(&state.db).await?)
}

async fn models_for(state: &AppState, user: Uuid) -> Result<AiModels, ApiError> {
    let ai = &state.ai;
    let selected = chosen(state, user).await?.filter(|m| ai.get(m).is_some());
    Ok(AiModels { models: ai.list(), default: ai.default_key(), selected })
}

/// The models the Ask brush can use, and yours.
#[oasgen(operation_id = "ai_models", tags("ask"))]
pub async fn ai_models(State(state): State<AppState>, me: CurrentUser) -> Result<Json<AiModels>, ApiError> {
    Ok(Json(models_for(&state, me.user.id).await?))
}

/// Pick the model your questions go to (null: the server's default).
#[oasgen(operation_id = "set_model", tags("ask"))]
pub async fn set_model(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<SetModelRequest>,
) -> Result<Json<AiModels>, ApiError> {
    if let Some(m) = &req.model
        && state.ai.get(m).is_none()
    {
        return Err(ApiError::BadRequest(format!("{m} is not one of the server's models")));
    }
    sqlx::query!("update users set ai_model = $1 where id = $2", req.model, me.user.id).execute(&state.db).await?;
    Ok(Json(models_for(&state, me.user.id).await?))
}

/// Ask about the page: see the module docs.
pub async fn ask(State(state): State<AppState>, me: CurrentUser, Json(req): Json<AskRequest>) -> Result<Response, ApiError> {
    let user = me.user.id;
    let preferred = chosen(&state, user).await?;
    let model = state
        .ai
        .pick(preferred.as_deref())
        .cloned()
        .ok_or_else(|| ApiError::Conflict("this server has no AI model set up".into()))?;
    let png = base64::engine::general_purpose::STANDARD
        .decode(req.image.as_bytes())
        .map_err(|_| ApiError::BadRequest("the image isn't base64".into()))?;
    if !png.starts_with(b"\x89PNG") {
        return Err(ApiError::BadRequest("the image isn't a PNG".into()));
    }
    let document: String = req.document.chars().take(200).collect();
    let mut earlier = sqlx::query!(
        "select question, reply, page from ask_exchanges where user_id = $1 and thread = $2 order by created_at desc limit $3",
        user,
        req.thread,
        HISTORY,
    )
    .fetch_all(&state.db)
    .await?;
    earlier.reverse();
    let mut messages = Vec::new();
    for e in earlier {
        messages.push(Message::text(
            Role::User,
            format!("(A question handwritten earlier{}; its page isn't shown again.)", on_page(e.page)),
        ));
        messages.push(Message::text(Role::Assistant, format!("<question>{}</question>\n{}", e.question, e.reply)));
    }
    let text = format!("This is {document:?}{}. Answer the question in the red box.", on_page(req.page));
    messages.push(Message::user(vec![Part::Image(req.image), Part::Text(text)]));
    let outline = state.outline.clone();
    let system = if outline.is_some() { format!("{SYSTEM}{LOOKUP}") } else { SYSTEM.to_string() };
    let tools = if outline.is_some() { crate::outline::Outline::tools() } else { Vec::new() };

    let (lines_tx, lines_rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        let (said_tx, mut said_rx) = mpsc::channel::<Said>(64);
        let run = move |name: String, input: serde_json::Value| {
            let outline = outline.clone();
            Box::pin(async move {
                let outline = outline.ok_or("there are no tools")?;
                outline.run_tool(&name, &input).await.map(|(text, _)| text)
            }) as futures::future::BoxFuture<'static, Result<String, String>>
        };
        let asking = state.ai.converse(&model, &system, messages, &tools, &run, said_tx);
        let forwarding = async {
            let mut reading = Reading::default();
            while let Some(said) = said_rx.recv().await {
                let shown = match said {
                    Said::Text(t) => reading.push(&t),
                    // Before a lookup: only the question's reading is kept.
                    Said::Aside(t) => {
                        reading.aside(&t);
                        continue;
                    }
                    Said::Tool { .. } => continue,
                };
                if !shown.is_empty() && lines_tx.send(line(json!({ "text": shown }))).await.is_err() {
                    return None;
                }
            }
            Some(reading)
        };
        let (result, reading) = tokio::join!(asking, forwarding);
        // Nobody reading: the tablet went away, so the reply isn't on the page.
        let Some(reading) = reading else { return };
        let (question, reply) = reading.finish();
        let result = result.and_then(|()| if reply.trim().is_empty() { Err(format!("{} gave no answer", model.key)) } else { Ok(()) });
        let last = match result {
            Ok(()) => {
                let stored = sqlx::query!(
                    "insert into ask_exchanges (id, user_id, thread, document, page, question, reply, model)
                     values ($1, $2, $3, $4, $5, $6, $7, $8)",
                    Uuid::new_v4(),
                    user,
                    req.thread,
                    document,
                    req.page,
                    question,
                    reply.trim(),
                    model.key,
                )
                .execute(&state.db)
                .await;
                if let Err(e) = stored {
                    eprintln!("nib-server: keeping an Ask exchange: {e}");
                }
                json!({ "done": true })
            }
            Err(e) => {
                eprintln!("nib-server: asking {}: {e}", model.key);
                json!({ "error": e })
            }
        };
        let _ = lines_tx.send(line(last)).await;
    });
    let body = futures::stream::unfold(lines_rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, std::io::Error>(b), rx)) });
    Ok(([(CONTENT_TYPE, "application/x-ndjson")], Body::from_stream(body)).into_response())
}

fn on_page(page: Option<i32>) -> String {
    page.map(|p| format!(", page {}", p + 1)).unwrap_or_default()
}

fn line(v: serde_json::Value) -> Bytes {
    let mut s = v.to_string();
    s.push('\n');
    Bytes::from(s)
}

/// Splits the model's output into its reading of the question (between
/// `<question>` tags at the start) and the reply, as it streams.
#[derive(Default)]
struct Reading {
    /// Held until the question's end tag is seen (or it's clear there is none).
    head: String,
    question: String,
    reply: String,
    in_reply: bool,
}

const OPEN: &str = "<question>";
const CLOSE: &str = "</question>";
/// A reading longer than this isn't one: everything is reply.
const MAX_QUESTION: usize = 4000;

impl Reading {
    /// Take `delta`; returns the reply text it adds.
    fn push(&mut self, delta: &str) -> String {
        if self.in_reply {
            return self.add_reply(delta);
        }
        self.head.push_str(delta);
        let start = self.head.trim_start();
        let opens = start.starts_with(OPEN) || (start.len() < OPEN.len() && OPEN.starts_with(start));
        if !opens || self.head.len() > MAX_QUESTION {
            // No reading given: all of it is the reply.
            self.in_reply = true;
            let all = std::mem::take(&mut self.head);
            return self.add_reply(all.trim_start());
        }
        let Some(end) = start.find(CLOSE) else { return String::new() };
        self.question = start[OPEN.len()..end].trim().to_string();
        let rest = start[end + CLOSE.len()..].trim_start().to_string();
        self.head.clear();
        self.in_reply = true;
        self.add_reply(&rest)
    }

    /// Take text the model wrote before using a tool: its reading of the
    /// question, if it is there, but none of it is reply.
    fn aside(&mut self, text: &str) {
        let had = self.reply.len();
        self.push(text);
        self.reply.truncate(had);
    }

    fn add_reply(&mut self, text: &str) -> String {
        let text = if self.reply.is_empty() { text.trim_start() } else { text };
        self.reply.push_str(text);
        text.to_string()
    }

    /// The question and the reply. A stream that ended inside the reading
    /// leaves no reply.
    fn finish(self) -> (String, String) {
        (self.question, self.reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(parts: &[&str]) -> (String, String, String) {
        let mut r = Reading::default();
        let shown: String = parts.iter().map(|p| r.push(p)).collect();
        let (q, reply) = r.finish();
        (q, reply, shown)
    }

    #[test]
    fn the_reading_is_kept_apart() {
        let (q, reply, shown) = run(&["<ques", "tion>What is 2", "+2?</question>\n\nIt's", " 4."]);
        assert_eq!(q, "What is 2+2?");
        assert_eq!(reply, "It's 4.");
        assert_eq!(shown, "It's 4.");
    }

    #[test]
    fn asides_keep_only_the_reading() {
        let mut r = Reading::default();
        r.aside("<question>Who is Vex?</question> Let me check your notes.");
        let shown = r.push("Vex is a rogue.");
        assert_eq!(r.finish(), ("Who is Vex?".to_string(), "Vex is a rogue.".to_string()));
        assert_eq!(shown, "Vex is a rogue.");
    }

    #[test]
    fn without_a_reading_everything_is_reply() {
        let (q, reply, shown) = run(&["Sure", ", it's 4."]);
        assert_eq!((q.as_str(), reply.as_str(), shown.as_str()), ("", "Sure, it's 4.", "Sure, it's 4."));
    }
}
