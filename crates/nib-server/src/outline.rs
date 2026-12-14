//! Outline (getoutline.com, or one's own), a wiki of notes, read from the
//! tablet through this server, which holds the API key: the tablet's
//! Outline app browses, searches and reads it, and asks questions answered
//! from it; the Ask brush can look things up in it too (`ask.rs`).
//!
//! Set up by `OUTLINE_URL` (the wiki's address) and `OUTLINE_API_KEY` (an
//! API key from Outline's Settings > API, best a read-only one). Without
//! them the endpoints answer 409 and the Ask brush has no lookup.
//!
//! Documents go to the tablet as blocks (a heading, a paragraph, a list
//! item, ...) of plain text: Markdown is read here, so the tablet only lays
//! them out. Links to other documents are listed with them, to open.
//!
//! `POST /outline/ask` is not in the OpenAPI spec (a stream, like
//! `/ask`): it takes [`OutlineAskRequest`] and answers
//! `application/x-ndjson`, one object per line: `{"step": "..."}` as the
//! model looks things up (`Searching for "Vex"`), `{"source": {"id": ...,
//! "title": ...}}` for each document it reads, `{"text": "..."}` as the
//! answer comes, then `{"done": true}` or `{"error": "..."}`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use oasgen::oasgen;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::ai::{Message, Part, Role, Said, Tool};
use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::models::{
    OutlineBlock, OutlineCollection, OutlineCollections, OutlineDocument, OutlineEntry, OutlineHit, OutlineHits, OutlineLink,
    OutlineSearchQuery, OutlineTree,
};
use crate::state::AppState;

/// Hits a search gives.
const HITS: usize = 12;
/// Hits the model's search gives.
const TOOL_HITS: usize = 8;
/// Most of a document the model is given to read, in characters.
const TOOL_READ: usize = 40_000;
/// How long the collections' names are kept.
const NAMES_FOR: Duration = Duration::from_secs(300);
/// Earlier questions and answers the model is shown.
const HISTORY: usize = 10;

/// An Outline wiki, through its API.
pub struct Outline {
    /// Up to and with `/api`.
    api: String,
    key: String,
    http: reqwest::Client,
    /// Collection names by id, and when they were read.
    names: Mutex<Option<(Instant, HashMap<String, String>)>>,
}

/// A document's place in a collection, from `collections.documents`.
#[derive(Debug, Deserialize)]
struct Node {
    id: String,
    title: String,
    #[serde(default)]
    children: Vec<Node>,
}

impl Outline {
    /// From `OUTLINE_URL` and `OUTLINE_API_KEY`: none if either isn't set.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("OUTLINE_URL").ok().filter(|u| !u.trim().is_empty())?;
        let key = std::env::var("OUTLINE_API_KEY").ok().filter(|k| !k.trim().is_empty())?;
        Some(Self::new(&url, key.trim()))
    }

    pub fn new(url: &str, key: &str) -> Self {
        let base = url.trim().trim_end_matches('/');
        let base = base.strip_suffix("/api").unwrap_or(base);
        let base = if base.contains("://") { base.to_string() } else { format!("https://{base}") };
        Outline { api: format!("{base}/api"), key: key.to_string(), http: crate::ai::http_client(), names: Mutex::new(None) }
    }

    /// The wiki's address, for logs.
    pub fn address(&self) -> &str {
        self.api.trim_end_matches("/api")
    }

    /// Call `method` (`documents.search`, ...) with `body`: its `data`.
    async fn call(&self, method: &str, body: Value) -> Result<Value, ApiError> {
        let response = self
            .http
            .post(format!("{}/{method}", self.api))
            .bearer_auth(&self.key)
            .json(&body)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| ApiError::Conflict(format!("Outline can't be reached: {e}")))?;
        let status = response.status().as_u16();
        let v: Value = response.json().await.unwrap_or(Value::Null);
        let message = v["message"].as_str().or(v["error"].as_str()).unwrap_or_default().to_string();
        match status {
            200..=299 => Ok(v["data"].clone()),
            401 | 403 => Err(ApiError::Conflict(format!("Outline refused this server's API key ({status} {message})"))),
            404 => Err(ApiError::NotFound("no such document in Outline".into())),
            _ => Err(ApiError::Conflict(format!("Outline answered {status}: {message}"))),
        }
    }

    /// Every collection, by name.
    pub async fn collections(&self) -> Result<Vec<OutlineCollection>, ApiError> {
        let data = self.call("collections.list", json!({ "limit": 100 })).await?;
        let mut all: Vec<OutlineCollection> = data
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| OutlineCollection {
                id: str_of(c, "id"),
                name: str_of(c, "name"),
                description: first_line(&str_of(c, "description")),
            })
            .collect();
        all.sort_by_key(|c| c.name.to_lowercase());
        let names = all.iter().map(|c| (c.id.clone(), c.name.clone())).collect();
        *self.names.lock().unwrap() = Some((Instant::now(), names));
        Ok(all)
    }

    /// A collection's name, from a recent read of the list.
    async fn collection_name(&self, id: &str) -> String {
        let fresh = |names: &Option<(Instant, HashMap<String, String>)>| {
            names.as_ref().filter(|(at, _)| at.elapsed() < NAMES_FOR).map(|(_, n)| n.get(id).cloned().unwrap_or_default())
        };
        if let Some(name) = fresh(&self.names.lock().unwrap()) {
            return name;
        }
        let _ = self.collections().await;
        fresh(&self.names.lock().unwrap()).unwrap_or_default()
    }

    /// A collection's documents, as they nest.
    pub async fn tree(&self, id: &str) -> Result<OutlineTree, ApiError> {
        let data = self.call("collections.documents", json!({ "id": id })).await?;
        let nodes: Vec<Node> = serde_json::from_value(data).unwrap_or_default();
        let mut documents = Vec::new();
        flatten(&nodes, 0, &mut documents);
        Ok(OutlineTree { collection: self.collection_name(id).await, documents })
    }

    /// Documents matching `query`, best first.
    pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<OutlineHit>, ApiError> {
        let data = self.call("documents.search", json!({ "query": query, "limit": limit })).await?;
        let mut hits = Vec::new();
        for h in data.as_array().into_iter().flatten() {
            let d = &h["document"];
            hits.push(OutlineHit {
                id: str_of(d, "id"),
                title: str_of(d, "title"),
                collection: self.collection_name(&str_of(d, "collectionId")).await,
                context: snippet(h["context"].as_str().unwrap_or_default()),
            });
        }
        Ok(hits)
    }

    /// A document's title, collection and Markdown text.
    async fn raw(&self, id: &str) -> Result<(Value, String), ApiError> {
        let d = self.call("documents.info", json!({ "id": id })).await?;
        let collection = self.collection_name(&str_of(&d, "collectionId")).await;
        Ok((d, collection))
    }

    /// A document, read into blocks.
    pub async fn document(&self, id: &str) -> Result<OutlineDocument, ApiError> {
        let (d, collection) = self.raw(id).await?;
        let (blocks, links) = blocks(&str_of(&d, "text"));
        Ok(OutlineDocument {
            id: str_of(&d, "id"),
            title: str_of(&d, "title"),
            collection,
            updated: str_of(&d, "updatedAt").get(..10).unwrap_or_default().to_string(),
            blocks,
            links,
        })
    }

    /// The tools a model gets to look things up.
    pub fn tools() -> Vec<Tool> {
        vec![
            Tool {
                name: "search_notes",
                description: "Search the person's notes (their Outline wiki) by words. Gives the best matching \
                              documents: their id, title, collection and a snippet around the match. Search for \
                              names, places and key words rather than whole questions, and try other words if \
                              nothing fits.",
                schema: json!({
                    "type": "object",
                    "properties": { "query": { "type": "string", "description": "Words to look for." } },
                    "required": ["query"],
                }),
            },
            Tool {
                name: "read_note",
                description: "Read one document of the person's notes in full (Markdown), by the id search_notes \
                              gave. Links in it to other documents look like /doc/<title>-<id>: that id reads them.",
                schema: json!({
                    "type": "object",
                    "properties": { "id": { "type": "string", "description": "The document's id." } },
                    "required": ["id"],
                }),
            },
        ]
    }

    /// Run one of [`tools`](Self::tools): what it gives the model, and the
    /// document it read, if it read one.
    pub async fn run_tool(&self, name: &str, input: &Value) -> Result<(String, Option<OutlineLink>), String> {
        let text = |key: &str| input[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        let fail = |e: ApiError| match e {
            ApiError::NotFound(m) | ApiError::Conflict(m) | ApiError::BadRequest(m) => m,
            other => format!("{other:?}"),
        };
        match name {
            "search_notes" => {
                let query = text("query").ok_or("give a query")?;
                let hits = self.search(&query, TOOL_HITS).await.map_err(fail)?;
                if hits.is_empty() {
                    return Ok((format!("Nothing in the notes matches {query:?}."), None));
                }
                let list: Vec<String> = hits
                    .iter()
                    .map(|h| format!("- id: {}\n  title: {}\n  collection: {}\n  snippet: {}", h.id, h.title, h.collection, h.context))
                    .collect();
                Ok((list.join("\n"), None))
            }
            "read_note" => {
                let id = text("id").ok_or("give a document id")?;
                let id = doc_id(&id).unwrap_or(id);
                let (d, collection) = self.raw(&id).await.map_err(fail)?;
                let (title, body) = (str_of(&d, "title"), str_of(&d, "text"));
                let mut body: String = body.chars().take(TOOL_READ).collect();
                if body.len() < str_of(&d, "text").len() {
                    body.push_str("\n\n[The rest of the document is left out: it is long.]");
                }
                let read = OutlineLink { id: str_of(&d, "id"), title: title.clone() };
                Ok((format!("# {title}\n(collection: {collection})\n\n{body}"), Some(read)))
            }
            _ => Err(format!("there is no tool {name}")),
        }
    }
}

fn str_of(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_string()
}

fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    plain(line)
}

fn flatten(nodes: &[Node], depth: i32, out: &mut Vec<OutlineEntry>) {
    for n in nodes {
        out.push(OutlineEntry { id: n.id.clone(), title: n.title.clone(), depth });
        flatten(&n.children, depth + 1, out);
    }
}

/// A search hit's context, as plain text: Outline marks the match up with
/// `<b>` and leaves Markdown in it.
fn snippet(context: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in context.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    let out = out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'");
    plain(&out)
}

/// Markdown's inline marks taken out of one line of text.
fn plain(text: &str) -> String {
    let (blocks, _) = blocks(text);
    let joined: Vec<String> = blocks.into_iter().map(|b| b.text).collect();
    joined.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The id in a link to an Outline document (`/doc/<slug>-<urlId>`, with or
/// without the address, or a document mention), if it is one.
fn doc_id(href: &str) -> Option<String> {
    let href = href.split(['#', '?']).next().unwrap_or_default();
    if href.starts_with("mention://") {
        return href.contains("/document/").then(|| href.rsplit('/').next().unwrap_or_default().to_string());
    }
    let (_, rest) = href.split_once("/doc/")?;
    let slug = rest.trim_end_matches('/').split('/').next().unwrap_or_default();
    let id = slug.rsplit('-').next().unwrap_or(slug);
    (!id.is_empty()).then(|| id.to_string())
}

/// Outline's notices (`:::info` ... `:::`) as quotes, which Markdown knows.
fn notices_as_quotes(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    let mut inside = false;
    for line in markdown.lines() {
        let t = line.trim();
        if t.starts_with(":::") && t[3..].chars().all(|c| c.is_ascii_alphanumeric()) {
            // `:::info` opens one, `:::` closes it.
            inside = !t[3..].is_empty();
            out.push('\n');
            continue;
        }
        if inside {
            out.push_str("> ");
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A document's Markdown as blocks of plain text, and the documents it links to.
pub fn blocks(markdown: &str) -> (Vec<OutlineBlock>, Vec<OutlineLink>) {
    let text = notices_as_quotes(markdown);
    let options = Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let mut b = Builder::default();
    for event in Parser::new_ext(&text, options) {
        b.event(event);
    }
    b.flush();
    (b.blocks, b.links)
}

#[derive(Default)]
struct Builder {
    blocks: Vec<OutlineBlock>,
    links: Vec<OutlineLink>,
    cur: Option<OutlineBlock>,
    /// Open lists: the next number of an ordered one.
    lists: Vec<Option<u64>>,
    quotes: usize,
    code: bool,
    /// Inside an image: its alt text is left out.
    image: bool,
    /// An open link: where it goes, and where its text starts in `cur`.
    link: Option<(String, usize)>,
}

impl Builder {
    fn block(kind: &str, depth: usize) -> OutlineBlock {
        OutlineBlock { kind: kind.into(), text: String::new(), depth: depth as i32, mark: String::new() }
    }

    fn flush(&mut self) {
        if let Some(mut b) = self.cur.take() {
            b.text = if b.kind == "code" { b.text.trim_end().to_string() } else { b.text.trim().to_string() };
            if b.kind == "row" {
                b.text = b.text.trim_end_matches('·').trim().to_string();
            }
            if !b.text.is_empty() {
                self.blocks.push(b);
            }
        }
    }

    /// The block text goes into: a paragraph (or quote) if none is open.
    fn cur(&mut self) -> &mut OutlineBlock {
        let kind = if self.quotes > 0 { "quote" } else { "p" };
        let depth = self.lists.len();
        self.cur.get_or_insert_with(|| Self::block(kind, depth))
    }

    fn push(&mut self, text: &str) {
        if !self.image {
            self.cur().text.push_str(text);
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                self.flush();
                let kind = match level as u8 {
                    1 => "h1",
                    2 => "h2",
                    _ => "h3",
                };
                self.cur = Some(Self::block(kind, 0));
            }
            Event::End(TagEnd::Heading(_) | TagEnd::Paragraph) => {
                // A paragraph in a list item is the item's text.
                if !self.cur.as_ref().is_some_and(|b| b.kind == "item") {
                    self.flush();
                }
            }
            Event::Start(Tag::Paragraph) => {
                if self.cur.as_ref().is_some_and(|b| b.kind == "item" && !b.text.trim().is_empty()) {
                    self.flush();
                }
            }
            Event::Start(Tag::List(start)) => {
                self.flush();
                self.lists.push(start);
            }
            Event::End(TagEnd::List(_)) => {
                self.flush();
                self.lists.pop();
            }
            Event::Start(Tag::Item) => {
                self.flush();
                let depth = self.lists.len().saturating_sub(1);
                let mark = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}.", *n - 1)
                    }
                    _ => "•".to_string(),
                };
                self.cur = Some(OutlineBlock { mark, ..Self::block("item", depth) });
            }
            Event::TaskListMarker(done) => {
                if let Some(b) = self.cur.as_mut().filter(|b| b.kind == "item") {
                    b.mark = if done { "done" } else { "todo" }.into();
                }
            }
            Event::End(TagEnd::Item) => self.flush(),
            Event::Start(Tag::BlockQuote(_)) => {
                self.flush();
                self.quotes += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                self.flush();
                self.quotes = self.quotes.saturating_sub(1);
            }
            Event::Start(Tag::CodeBlock(_)) => {
                self.flush();
                self.code = true;
                self.cur = Some(Self::block("code", 0));
            }
            Event::End(TagEnd::CodeBlock) => {
                self.code = false;
                self.flush();
            }
            Event::Start(Tag::TableHead | Tag::TableRow) => {
                self.flush();
                self.cur = Some(Self::block("row", 0));
            }
            Event::End(TagEnd::TableCell) => self.push(" · "),
            Event::End(TagEnd::TableHead | TagEnd::TableRow) => self.flush(),
            Event::Start(Tag::Image { .. }) => self.image = true,
            Event::End(TagEnd::Image) => self.image = false,
            Event::Start(Tag::Link { dest_url, .. }) => {
                let at = self.cur().text.len();
                self.link = Some((dest_url.to_string(), at));
            }
            Event::End(TagEnd::Link) => {
                let Some((href, at)) = self.link.take() else { return };
                let title = self.cur.as_ref().and_then(|b| b.text.get(at..)).unwrap_or_default().trim().trim_start_matches('@').to_string();
                if let Some(id) = doc_id(&href)
                    && !title.is_empty()
                    && !self.links.iter().any(|l| l.id == id)
                {
                    self.links.push(OutlineLink { id, title });
                }
            }
            Event::Text(t) => {
                // Outline writes an empty line as a lone backslash.
                if !self.code && t.trim() == "\\" {
                    return;
                }
                self.push(&t);
            }
            Event::Code(t) => self.push(&t),
            Event::SoftBreak => self.push(" "),
            Event::HardBreak => self.push("\n"),
            Event::Rule => {
                self.flush();
                self.blocks.push(OutlineBlock { text: String::new(), ..Self::block("rule", 0) });
            }
            _ => {}
        }
    }
}

fn outline(state: &AppState) -> Result<&Arc<Outline>, ApiError> {
    state.outline.as_ref().ok_or_else(|| ApiError::Conflict("this nib server isn't connected to Outline".into()))
}

/// Outline's collections.
#[oasgen(operation_id = "outline_collections", tags("outline"))]
pub async fn collections(State(state): State<AppState>, _me: CurrentUser) -> Result<Json<OutlineCollections>, ApiError> {
    Ok(Json(OutlineCollections { collections: outline(&state)?.collections().await? }))
}

/// A collection's documents, in order, as they nest.
#[oasgen(operation_id = "outline_collection", tags("outline"))]
pub async fn collection(State(state): State<AppState>, _me: CurrentUser, Path(id): Path<String>) -> Result<Json<OutlineTree>, ApiError> {
    Ok(Json(outline(&state)?.tree(&id).await?))
}

/// Search Outline.
#[oasgen(operation_id = "outline_search", tags("outline"))]
pub async fn search(
    State(state): State<AppState>,
    _me: CurrentUser,
    Query(q): Query<OutlineSearchQuery>,
) -> Result<Json<OutlineHits>, ApiError> {
    let query = q.query.trim();
    if query.is_empty() {
        return Ok(Json(OutlineHits { hits: Vec::new() }));
    }
    Ok(Json(OutlineHits { hits: outline(&state)?.search(query, HITS).await? }))
}

/// A document, as blocks of text.
#[oasgen(operation_id = "outline_document", tags("outline"))]
pub async fn document(State(state): State<AppState>, _me: CurrentUser, Path(id): Path<String>) -> Result<Json<OutlineDocument>, ApiError> {
    Ok(Json(outline(&state)?.document(&id).await?))
}

#[derive(Debug, Deserialize)]
pub struct OutlineAskRequest {
    pub question: String,
    /// Earlier questions and answers, oldest first, for a follow-up.
    #[serde(default)]
    pub history: Vec<Exchange>,
}

#[derive(Debug, Deserialize)]
pub struct Exchange {
    pub question: String,
    pub answer: String,
}

const SYSTEM: &str = "\
You answer questions from the person's notes, which they keep in Outline, a wiki. They read your answer on an \
e-ink tablet.

Look the answer up before answering: search the notes with search_notes (names, places, key words; try other \
words if nothing fits) and read the documents that look relevant with read_note. Answer from what the notes say. \
If the notes don't cover something, say so; you may then add what you'd suggest, saying that it isn't from the \
notes. Mention the documents you used by title.

Write plain text in short paragraphs: no Markdown, headings, tables or emoji. Keep it brief unless they ask for \
more; they can always ask a follow-up.";

/// What a tool use is shown as on the tablet while it runs.
pub fn step_text(name: &str, input: &Value) -> String {
    match name {
        "search_notes" => format!("Searching for “{}”", input["query"].as_str().unwrap_or_default().trim()),
        "read_note" => "Reading a document".to_string(),
        other => format!("Using {other}"),
    }
}

/// Ask about the notes: see the module docs.
pub async fn ask(State(state): State<AppState>, me: CurrentUser, Json(req): Json<OutlineAskRequest>) -> Result<Response, ApiError> {
    let outline = outline(&state)?.clone();
    let preferred = crate::ask::chosen(&state, me.user.id).await?;
    let model = state
        .ai
        .pick(preferred.as_deref())
        .cloned()
        .ok_or_else(|| ApiError::Conflict("this server has no AI model set up".into()))?;
    let question: String = req.question.trim().chars().take(4000).collect();
    if question.is_empty() {
        return Err(ApiError::BadRequest("ask something".into()));
    }
    let mut messages = Vec::new();
    let skip = req.history.len().saturating_sub(HISTORY);
    for e in req.history.into_iter().skip(skip) {
        messages.push(Message::text(Role::User, e.question.chars().take(4000).collect::<String>()));
        messages.push(Message::text(Role::Assistant, e.answer.chars().take(8000).collect::<String>()));
    }
    messages.push(Message::user(vec![Part::Text(question)]));

    let (lines_tx, lines_rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        let sources = lines_tx.clone();
        let read = Arc::new(Mutex::new(Vec::<String>::new()));
        let run = move |name: String, input: Value| {
            let (outline, sources, read) = (outline.clone(), sources.clone(), read.clone());
            Box::pin(async move {
                let (text, doc) = outline.run_tool(&name, &input).await?;
                if let Some(doc) = doc {
                    let new = {
                        let mut read = read.lock().unwrap();
                        let new = !read.contains(&doc.id);
                        read.push(doc.id.clone());
                        new
                    };
                    if new {
                        let _ = sources.send(line(json!({ "source": { "id": doc.id, "title": doc.title } }))).await;
                    }
                }
                Ok(text)
            }) as futures::future::BoxFuture<'static, Result<String, String>>
        };
        let (said_tx, mut said_rx) = mpsc::channel::<Said>(64);
        let tools = Outline::tools();
        let asking = state.ai.converse(&model, SYSTEM, messages, &tools, &run, said_tx);
        let forwarding = async {
            while let Some(said) = said_rx.recv().await {
                let v = match said {
                    Said::Text(t) => json!({ "text": t }),
                    Said::Aside(_) => continue,
                    Said::Tool { name, input } => json!({ "step": step_text(&name, &input) }),
                };
                if lines_tx.send(line(v)).await.is_err() {
                    return;
                }
            }
        };
        let (result, ()) = tokio::join!(asking, forwarding);
        let last = match result {
            Ok(()) => json!({ "done": true }),
            Err(e) => {
                eprintln!("nib-server: asking {} about Outline: {e}", model.key);
                json!({ "error": e })
            }
        };
        let _ = lines_tx.send(line(last)).await;
    });
    let body = futures::stream::unfold(lines_rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, std::io::Error>(b), rx)) });
    Ok(([(CONTENT_TYPE, "application/x-ndjson")], Body::from_stream(body)).into_response())
}

pub(crate) fn line(v: Value) -> Bytes {
    let mut s = v.to_string();
    s.push('\n');
    Bytes::from(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(md: &str) -> Vec<(String, String, i32, String)> {
        blocks(md).0.into_iter().map(|b| (b.kind, b.text, b.depth, b.mark)).collect()
    }

    fn b(kind: &str, text: &str, depth: i32, mark: &str) -> (String, String, i32, String) {
        (kind.into(), text.into(), depth, mark.into())
    }

    #[test]
    fn markdown_becomes_blocks() {
        let md = "# Vex\n\nA **tiefling** rogue,\nwith `daggers`.\n\\\n## Items\n\n- Cloak\n  - of *elvenkind*\n- [x] Ring\n\n1. One\n2. Two\n\n> Quoted\n\n---\n\n```\nlet x;\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n";
        assert_eq!(
            kinds(md),
            [
                b("h1", "Vex", 0, ""),
                b("p", "A tiefling rogue, with daggers.", 0, ""),
                b("h2", "Items", 0, ""),
                b("item", "Cloak", 0, "•"),
                b("item", "of elvenkind", 1, "•"),
                b("item", "Ring", 0, "done"),
                b("item", "One", 0, "1."),
                b("item", "Two", 0, "2."),
                b("quote", "Quoted", 0, ""),
                b("rule", "", 0, ""),
                b("code", "let x;", 0, ""),
                b("row", "A · B", 0, ""),
                b("row", "1 · 2", 0, ""),
            ]
        );
    }

    #[test]
    fn notices_read_as_quotes_and_images_are_left_out() {
        let md = ":::warning\nBeware the **dragon**.\n:::\n\n![a map](/api/attachments.redirect?id=1)\n\nAfter.";
        assert_eq!(kinds(md), [b("quote", "Beware the dragon.", 0, ""), b("p", "After.", 0, "")]);
    }

    #[test]
    fn links_to_documents_are_collected() {
        let md = "Met [Lord Vex](/doc/lord-vex-AbC123xyZ9) and [Vex again](https://wiki.example.com/doc/lord-vex-AbC123xyZ9#top), \
                  @[The Keep](mention://u1/document/d-uuid-2) and [elsewhere](https://example.com).";
        let (blocks, links) = blocks(md);
        assert_eq!(blocks[0].text, "Met Lord Vex and Vex again, @The Keep and elsewhere.");
        let got: Vec<(&str, &str)> = links.iter().map(|l| (l.id.as_str(), l.title.as_str())).collect();
        assert_eq!(got, [("AbC123xyZ9", "Lord Vex"), ("d-uuid-2", "The Keep")]);
    }

    #[test]
    fn snippets_and_ids() {
        assert_eq!(snippet("the <b>red</b> &amp; **gold** dragon"), "the red & gold dragon");
        assert_eq!(doc_id("/doc/a-b-c-XyZ"), Some("XyZ".into()));
        assert_eq!(doc_id("https://x.org/doc/plain"), Some("plain".into()));
        assert_eq!(doc_id("https://x.org/collection/y"), None);
        assert_eq!(Outline::new("wiki.example.com/api/", "k").api, "https://wiki.example.com/api");
        assert_eq!(Outline::new("http://localhost:3000", "k").address(), "http://localhost:3000");
    }

    #[test]
    fn trees_flatten_in_order() {
        let nodes: Vec<Node> = serde_json::from_value(json!([
            { "id": "a", "title": "A", "children": [{ "id": "a1", "title": "A1", "children": [] }] },
            { "id": "b", "title": "B" },
        ]))
        .unwrap();
        let mut out = Vec::new();
        flatten(&nodes, 0, &mut out);
        let got: Vec<(&str, i32)> = out.iter().map(|e| (e.id.as_str(), e.depth)).collect();
        assert_eq!(got, [("a", 0), ("a1", 1), ("b", 0)]);
    }
}
