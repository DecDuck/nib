//! Language models, for the notebook's Ask brush (`ask.rs`).
//!
//! The admin sets them up in a JSON file named by `NIB_AI_CONFIG`: providers,
//! each with its models, and the default. Keys come from environment
//! variables, so the file itself holds no secrets:
//!
//! ```json
//! {
//!   "default": "anthropic/claude-opus-5-5",
//!   "providers": [
//!     { "id": "anthropic", "kind": "anthropic", "api_key_env": "ANTHROPIC_API_KEY",
//!       "models": [{ "id": "claude-opus-5-5", "label": "Claude Opus 5.5", "effort": "low", "fallbacks": true }] },
//!     { "id": "local", "kind": "openai", "base_url": "http://ollama:11434/v1",
//!       "models": [{ "id": "qwen3-vl", "label": "Qwen3-VL (local)" }] }
//!   ]
//! }
//! ```
//!
//! Two kinds of provider cover most models: `anthropic` (the Messages API)
//! and `openai`, any server with OpenAI's chat completions API (OpenAI
//! itself, OpenRouter, Ollama, vLLM, LM Studio, Gemini's compatible endpoint,
//! ...). Either way the model has to read images (the Ask brush sends the
//! page) and use tools (looking things up in Outline, `outline.rs`).
//! Replies are streamed, and [`Ai::converse`] runs the tools a model asks
//! for until it answers.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::models::AiModel;

/// Anthropic's API version (the `anthropic-version` header).
const ANTHROPIC_VERSION: &str = "2026-10-21";
/// Lets a declined request be retried on another model inside the same call.
const ANTHROPIC_FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const DEFAULT_MAX_TOKENS: u32 = 4096;
/// Most a reply may take, from the request to its last word.
const REPLY_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Anthropic,
    Openai,
}

#[derive(Debug, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    default: Option<String>,
    /// The model that reads handwriting when MyScript isn't set up
    /// (`handwriting.rs`): best a small, cheap one. Else the default.
    #[serde(default)]
    handwriting: Option<String>,
    #[serde(default)]
    providers: Vec<ProviderConfig>,
}

#[derive(Debug, Deserialize)]
struct ProviderConfig {
    id: String,
    kind: Kind,
    /// The API's base URL; Anthropic's own by default. For `openai`, the
    /// part before `/chat/completions`.
    #[serde(default)]
    base_url: Option<String>,
    /// The environment variable with the API key (none for a local server).
    #[serde(default)]
    api_key_env: Option<String>,
    models: Vec<ModelConfig>,
}

#[derive(Debug, Deserialize)]
struct ModelConfig {
    id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    max_tokens: Option<u32>,
    /// Anthropic: `output_config.effort` (low, medium, high, ...); OpenAI-style:
    /// `reasoning_effort` (minimal, low, medium, high), for reasoning models.
    #[serde(default)]
    effort: Option<String>,
    /// Anthropic: if the model declines, let the API answer with another
    /// (`fallbacks: "default"`). Only for models that support it.
    #[serde(default)]
    fallbacks: bool,
}

struct Provider {
    kind: Kind,
    base_url: String,
    api_key: Option<String>,
}

/// A model to ask.
#[derive(Clone)]
pub struct Model {
    /// `<provider>/<model>`.
    pub key: String,
    pub label: String,
    id: String,
    max_tokens: u32,
    effort: Option<String>,
    fallbacks: bool,
    provider: Arc<Provider>,
}

/// Who said a [`Message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

/// A piece of a message.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    /// A PNG, base64.
    Image(String),
    /// The model asks for a tool to be run.
    ToolUse { id: String, name: String, input: Value },
    /// What the tool gave back.
    ToolResult { id: String, content: String, is_error: bool },
    /// Something only its provider reads, sent back as it came (Anthropic's
    /// thinking blocks, which a tool-using turn must carry on with).
    Opaque(Value),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    pub fn user(parts: Vec<Part>) -> Self {
        Message { role: Role::User, parts }
    }

    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Message { role, parts: vec![Part::Text(text.into())] }
    }
}

/// A tool the model may use: its input is a JSON object to `schema`.
#[derive(Debug, Clone)]
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

/// Runs a tool the model asked for: (name, input) to what it gives back, or
/// why it couldn't (shown to the model as an error).
pub type RunTool<'a> = &'a (dyn Fn(String, Value) -> BoxFuture<'static, Result<String, String>> + Send + Sync);

/// What a conversation says, as it comes (see [`Ai::converse`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Said {
    /// The answer's text.
    Text(String),
    /// Text the model wrote before going off to use a tool ("Let me look
    /// that up."): not part of the answer.
    Aside(String),
    /// A tool is about to run.
    Tool { name: String, input: Value },
}

/// One request: the conversation so far, and the tools it may use.
struct Request<'a> {
    system: &'a str,
    messages: &'a [Message],
    tools: &'a [Tool],
    /// Answer now, with no more tools (the last round).
    no_tools: bool,
}

/// What one request streams out.
#[derive(Debug, PartialEq)]
enum Delta {
    Text(String),
    /// A tool use began: text before it was an aside.
    ToolStart,
}

/// How a reply ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Done,
    Tools,
    /// The model refused (Anthropic's `refusal` stop reason).
    Declined,
}

/// A whole reply: its parts and how it ended.
#[derive(Debug)]
struct Step {
    parts: Vec<Part>,
    stop: Stop,
}

/// Most requests one conversation makes: tool rounds, then a last answer.
const MAX_ROUNDS: usize = 8;
/// Text held back at the start of a round, in case a tool use follows (it
/// is then an aside).
const HOLD: usize = 240;

/// The models the server can ask.
pub struct Ai {
    models: Vec<Model>,
    default: Option<String>,
    handwriting: Option<String>,
    /// Providers left out because their key isn't set, as messages.
    pub skipped: Vec<String>,
    http: reqwest::Client,
}

impl Default for Ai {
    fn default() -> Self {
        Ai { models: Vec::new(), default: None, handwriting: None, skipped: Vec::new(), http: http_client() }
    }
}

impl Ai {
    /// From `NIB_AI_CONFIG` (a JSON file); none set = no models.
    pub fn from_env() -> Result<Self, String> {
        match std::env::var_os("NIB_AI_CONFIG") {
            Some(path) => Self::load(Path::new(&path)),
            None => Ok(Self::default()),
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        Self::parse(&text, |name| std::env::var(name).ok()).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The configuration in `text`, with keys looked up by `env`. A provider
    /// whose key isn't set is left out (see `skipped`), so a server set up
    /// before its keys are starts, without those models.
    pub fn parse(text: &str, env: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let file: ConfigFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let mut models: Vec<Model> = Vec::new();
        let (mut skipped, mut keyless) = (Vec::new(), Vec::new());
        for p in file.providers {
            if p.id.is_empty() || p.id.contains('/') {
                return Err(format!("provider id {:?} must be non-empty, without '/'", p.id));
            }
            let api_key = match &p.api_key_env {
                Some(name) => match env(name).filter(|k| !k.is_empty()) {
                    Some(key) => Some(key),
                    None => {
                        skipped.push(format!("{name} is not set: provider {} left out", p.id));
                        keyless.extend(p.models.iter().map(|m| format!("{}/{}", p.id, m.id)));
                        continue;
                    }
                },
                None => None,
            };
            let base_url = match (p.kind, p.base_url) {
                (_, Some(url)) => url.trim_end_matches('/').to_string(),
                (Kind::Anthropic, None) => "https://api.anthropic.com".to_string(),
                (Kind::Openai, None) => OPENAI.to_string(),
            };
            let provider = Arc::new(Provider { kind: p.kind, base_url, api_key });
            for m in p.models {
                let key = format!("{}/{}", p.id, m.id);
                if models.iter().any(|x| x.key == key) {
                    return Err(format!("model {key} is listed twice"));
                }
                models.push(Model {
                    label: m.label.unwrap_or_else(|| m.id.clone()),
                    key,
                    id: m.id,
                    max_tokens: m.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
                    effort: m.effort,
                    fallbacks: m.fallbacks,
                    provider: provider.clone(),
                });
            }
        }
        let mut default = file.default;
        if let Some(d) = &default
            && !models.iter().any(|m| &m.key == d)
        {
            if !keyless.contains(d) {
                let hint = match models.iter().find(|m| m.id == *d) {
                    Some(m) => format!(" (models are named <provider>/<model>: did you mean {}?)", m.key),
                    None => String::new(),
                };
                return Err(format!("the default model {d} isn't one of the providers' models{hint}"));
            }
            // Its provider has no key: the first model that is there instead.
            default = None;
        }
        if let Some(h) = &file.handwriting
            && !models.iter().any(|m| &m.key == h)
            && !keyless.contains(h)
        {
            return Err(format!("the handwriting model {h} isn't one of the providers' models"));
        }
        Ok(Ai { handwriting: file.handwriting.filter(|h| models.iter().any(|m| &m.key == h)), models, default, skipped, http: http_client() })
    }

    pub fn list(&self) -> Vec<AiModel> {
        self.models.iter().map(|m| AiModel { id: m.key.clone(), label: m.label.clone() }).collect()
    }

    /// The configured default: as set, or else the first model.
    pub fn default_key(&self) -> Option<String> {
        self.default.clone().or_else(|| self.models.first().map(|m| m.key.clone()))
    }

    /// The model set up to read handwriting, if one is.
    pub fn handwriting(&self) -> Option<&Model> {
        self.handwriting.as_deref().and_then(|k| self.get(k))
    }

    pub fn get(&self, key: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.key == key)
    }

    /// `preferred` if it is still set up, else the default.
    pub fn pick(&self, preferred: Option<&str>) -> Option<&Model> {
        preferred.and_then(|k| self.get(k)).or_else(|| self.default_key().and_then(|k| self.get(&k)))
    }

    /// Run a conversation: ask `model`, run the tools it asks for, give it
    /// what they returned, and ask again, until it answers without a tool
    /// (at most [`MAX_ROUNDS`] requests: the last may not use one). What is
    /// said goes to `out` as it comes.
    ///
    /// Each round's first [`HOLD`] characters are held back until it is
    /// clear no tool use follows them; text that does go before one is an
    /// [`Said::Aside`]. Returns once the answer is complete, or with why it
    /// isn't (also when `out` is closed: no one is reading).
    pub async fn converse(
        &self,
        model: &Model,
        system: &str,
        mut messages: Vec<Message>,
        tools: &[Tool],
        run: RunTool<'_>,
        out: mpsc::Sender<Said>,
    ) -> Result<(), String> {
        let gone = || "the reply was no longer wanted".to_string();
        let mut wrote = false;
        for round in 0..MAX_ROUNDS {
            let request = Request { system, messages: &messages, tools, no_tools: round + 1 == MAX_ROUNDS };
            let (tx, mut rx) = mpsc::channel::<Delta>(64);
            let stepping = self.step(model, &request, tx);
            let forwarding = async {
                let (mut held, mut flowing, mut said) = (String::new(), false, false);
                while let Some(delta) = rx.recv().await {
                    let s = match delta {
                        Delta::Text(t) if flowing => Said::Text(t),
                        Delta::Text(t) => {
                            held.push_str(&t);
                            if held.len() < HOLD {
                                continue;
                            }
                            flowing = true;
                            Said::Text(std::mem::take(&mut held))
                        }
                        Delta::ToolStart if held.is_empty() => {
                            flowing = false;
                            continue;
                        }
                        Delta::ToolStart => {
                            flowing = false;
                            Said::Aside(std::mem::take(&mut held))
                        }
                    };
                    said = true;
                    out.send(s).await.map_err(|_| gone())?;
                }
                if !held.is_empty() {
                    said = true;
                    out.send(Said::Text(held)).await.map_err(|_| gone())?;
                }
                Ok::<bool, String>(said)
            };
            let (step, said) = tokio::join!(stepping, forwarding);
            let step = step?;
            wrote |= said?;
            let uses: Vec<(String, String, Value)> = step
                .parts
                .iter()
                .filter_map(|p| match p {
                    Part::ToolUse { id, name, input } => Some((id.clone(), name.clone(), input.clone())),
                    _ => None,
                })
                .collect();
            match step.stop {
                Stop::Declined if !wrote => return Err(format!("{} declined to answer", model.key)),
                Stop::Declined => return Ok(()),
                _ if uses.is_empty() => {
                    return if wrote { Ok(()) } else { Err(format!("{} sent no reply", model.key)) };
                }
                _ => {}
            }
            messages.push(Message { role: Role::Assistant, parts: step.parts });
            let mut results = Vec::new();
            for (id, name, input) in uses {
                out.send(Said::Tool { name: name.clone(), input: input.clone() }).await.map_err(|_| gone())?;
                let (content, is_error) = match run(name, input).await {
                    Ok(c) => (c, false),
                    Err(e) => (e, true),
                };
                results.push(Part::ToolResult { id, content, is_error });
            }
            messages.push(Message::user(results));
        }
        Ok(())
    }

    /// One request, streamed: text and tool starts to `out` as they come,
    /// the whole reply at the end.
    async fn step(&self, model: &Model, request: &Request<'_>, out: mpsc::Sender<Delta>) -> Result<Step, String> {
        let p = &model.provider;
        let http = match p.kind {
            Kind::Anthropic => {
                let mut body = anthropic_body(model, request);
                let mut r = self
                    .http
                    .post(format!("{}/v1/messages", p.base_url))
                    .header("anthropic-version", ANTHROPIC_VERSION);
                if model.fallbacks {
                    body["fallbacks"] = json!("default");
                    r = r.header("anthropic-beta", ANTHROPIC_FALLBACK_BETA);
                }
                if let Some(key) = &p.api_key {
                    r = r.header("x-api-key", key);
                }
                r.json(&body)
            }
            Kind::Openai => {
                let mut r = self.http.post(format!("{}/chat/completions", p.base_url));
                if let Some(key) = &p.api_key {
                    r = r.bearer_auth(key);
                }
                r.json(&openai_body(model, request))
            }
        };
        let response = http.send().await.map_err(|e| format!("{}: {e}", model.key))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let detail: String = body.chars().take(400).collect();
            return Err(format!("{} answered {status}: {detail}", model.key));
        }
        let mut sse = Sse::default();
        let mut reply = Reply::new(p.kind);
        let mut bytes = response.bytes_stream();
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.map_err(|e| format!("{}: {e}", model.key))?;
            for data in sse.push(&chunk) {
                for delta in reply.event(&data).map_err(|e| format!("{}: {e}", model.key))? {
                    out.send(delta).await.map_err(|_| "the reply was no longer wanted".to_string())?;
                }
                if reply.ended {
                    return Ok(reply.finish());
                }
            }
        }
        // Anthropic ends with message_stop, OpenAI with [DONE]; but a
        // stream that just ends after something is taken as complete.
        if reply.is_empty() { Err(format!("{} sent no reply", model.key)) } else { Ok(reply.finish()) }
    }
}

pub(crate) fn http_client() -> reqwest::Client {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // ring, as sqlx's TLS uses: aws-lc-rs (rustls's choice) needs cmake to
    // build. Also the process's default, for any other reqwest client in it
    // (reqwest is built without a provider of its own).
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let _ = provider.clone().install_default();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .connect_timeout(Duration::from_secs(15))
        .timeout(REPLY_TIMEOUT)
        .build()
        .expect("an HTTP client")
}

fn anthropic_part(part: &Part) -> Value {
    match part {
        Part::Text(t) => json!({ "type": "text", "text": t }),
        Part::Image(png) => json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": png } }),
        Part::ToolUse { id, name, input } => json!({ "type": "tool_use", "id": id, "name": name, "input": input }),
        Part::ToolResult { id, content, is_error } => {
            json!({ "type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error })
        }
        Part::Opaque(v) => v.clone(),
    }
}

fn anthropic_body(model: &Model, request: &Request) -> Value {
    let messages: Vec<Value> = request
        .messages
        .iter()
        .map(|m| {
            let role = if m.role == Role::User { "user" } else { "assistant" };
            json!({ "role": role, "content": m.parts.iter().map(anthropic_part).collect::<Vec<_>>() })
        })
        .collect();
    let mut body = json!({
        "model": model.id,
        "max_tokens": model.max_tokens,
        "stream": true,
        "system": request.system,
        "messages": messages,
    });
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.schema }))
            .collect();
        body["tools"] = tools.into();
        if request.no_tools {
            body["tool_choice"] = json!({ "type": "none" });
        }
    }
    if let Some(effort) = &model.effort {
        body["output_config"] = json!({ "effort": effort });
    }
    body
}

/// OpenAI's own API, the default `base_url` for an `openai` provider.
const OPENAI: &str = "https://api.openai.com/v1";

fn openai_body(model: &Model, request: &Request) -> Value {
    let mut messages = vec![json!({ "role": "system", "content": request.system })];
    for m in request.messages {
        match m.role {
            Role::User => {
                // Tool results are messages of their own; the rest is one.
                let mut content = Vec::new();
                for part in &m.parts {
                    match part {
                        Part::Text(t) => content.push(json!({ "type": "text", "text": t })),
                        Part::Image(png) => content.push(
                            json!({ "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{png}") } }),
                        ),
                        Part::ToolResult { id, content: c, is_error } => {
                            let c = if *is_error { format!("Error: {c}") } else { c.clone() };
                            messages.push(json!({ "role": "tool", "tool_call_id": id, "content": c }));
                        }
                        Part::ToolUse { .. } | Part::Opaque(_) => {}
                    }
                }
                match content.as_slice() {
                    [] => {}
                    [only] if only["type"] == "text" => messages.push(json!({ "role": "user", "content": only["text"] })),
                    _ => messages.push(json!({ "role": "user", "content": content })),
                }
            }
            Role::Assistant => {
                let text: String = m.parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None }).collect();
                let calls: Vec<Value> = m
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::ToolUse { id, name, input } => Some(json!({
                            "id": id, "type": "function", "function": { "name": name, "arguments": input.to_string() },
                        })),
                        _ => None,
                    })
                    .collect();
                let mut msg = json!({ "role": "assistant", "content": text });
                if !calls.is_empty() {
                    msg["tool_calls"] = calls.into();
                }
                messages.push(msg);
            }
        }
    }
    let mut body = json!({ "model": model.id, "stream": true, "messages": messages });
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t| json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.schema } }))
            .collect();
        body["tools"] = tools.into();
        if request.no_tools {
            body["tool_choice"] = "none".into();
        }
    }
    // OpenAI's own API refuses `max_tokens` for its reasoning models; other
    // servers with this API know only `max_tokens`.
    let limit = if model.provider.base_url.starts_with(OPENAI) { "max_completion_tokens" } else { "max_tokens" };
    body[limit] = model.max_tokens.into();
    if let Some(effort) = &model.effort {
        body["reasoning_effort"] = effort.as_str().into();
    }
    body
}

/// A reply being streamed in, put together from its events.
struct Reply {
    kind: Kind,
    /// Anthropic: the content blocks by index, as they build up; OpenAI: the
    /// text, as one block.
    blocks: Vec<Value>,
    /// Tool inputs (Anthropic) or arguments (OpenAI) by block or call
    /// index, as JSON text so far.
    json: Vec<String>,
    /// OpenAI: the tool calls (id, name) by index.
    calls: Vec<(String, String)>,
    stop: Stop,
    ended: bool,
}

impl Reply {
    fn new(kind: Kind) -> Self {
        Reply { kind, blocks: Vec::new(), json: Vec::new(), calls: Vec::new(), stop: Stop::Done, ended: false }
    }

    fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.calls.is_empty()
    }

    /// Take one event's data: what it adds, or the error it reports.
    fn event(&mut self, data: &str) -> Result<Vec<Delta>, String> {
        match self.kind {
            Kind::Anthropic => self.anthropic(data),
            Kind::Openai => self.openai(data),
        }
    }

    fn anthropic(&mut self, data: &str) -> Result<Vec<Delta>, String> {
        let Ok(v) = serde_json::from_str::<Value>(data) else { return Ok(Vec::new()) };
        let i = v["index"].as_u64().unwrap_or(0) as usize;
        let mut out = Vec::new();
        match v["type"].as_str() {
            Some("content_block_start") => {
                if self.blocks.len() <= i {
                    self.blocks.resize(i + 1, Value::Null);
                    self.json.resize(i + 1, String::new());
                }
                self.blocks[i] = v["content_block"].clone();
                if v["content_block"]["type"] == "tool_use" {
                    out.push(Delta::ToolStart);
                }
            }
            Some("content_block_delta") => {
                let (Some(block), d) = (self.blocks.get_mut(i), &v["delta"]) else { return Ok(out) };
                let append = |block: &mut Value, key: &str, more: &str| {
                    let now = block[key].as_str().unwrap_or_default().to_string();
                    block[key] = format!("{now}{more}").into();
                };
                match d["type"].as_str() {
                    Some("text_delta") => {
                        let t = d["text"].as_str().unwrap_or_default();
                        append(block, "text", t);
                        if !t.is_empty() {
                            out.push(Delta::Text(t.to_string()));
                        }
                    }
                    Some("input_json_delta") => self.json[i].push_str(d["partial_json"].as_str().unwrap_or_default()),
                    Some("thinking_delta") => append(block, "thinking", d["thinking"].as_str().unwrap_or_default()),
                    Some("signature_delta") => block["signature"] = d["signature"].clone(),
                    _ => {}
                }
            }
            Some("content_block_stop") => {
                if let Some(block) = self.blocks.get_mut(i)
                    && block["type"] == "tool_use"
                {
                    let text = self.json[i].trim();
                    block["input"] = if text.is_empty() { json!({}) } else { serde_json::from_str(text).unwrap_or(json!({})) };
                }
            }
            Some("message_delta") => match v["delta"]["stop_reason"].as_str() {
                Some("refusal") => self.stop = Stop::Declined,
                Some("tool_use") => self.stop = Stop::Tools,
                _ => {}
            },
            Some("message_stop") => self.ended = true,
            Some("error") => return Err(v["error"]["message"].as_str().unwrap_or("an error").to_string()),
            _ => {}
        }
        Ok(out)
    }

    fn openai(&mut self, data: &str) -> Result<Vec<Delta>, String> {
        if data.trim() == "[DONE]" {
            self.ended = true;
            return Ok(Vec::new());
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { return Ok(Vec::new()) };
        if let Some(e) = v.get("error") {
            return Err(e["message"].as_str().unwrap_or("an error").to_string());
        }
        let mut out = Vec::new();
        let choice = &v["choices"][0];
        if let Some(t) = choice["delta"]["content"].as_str()
            && !t.is_empty()
        {
            if self.blocks.is_empty() {
                self.blocks.push(json!({ "type": "text", "text": "" }));
            }
            let now = self.blocks[0]["text"].as_str().unwrap_or_default().to_string();
            self.blocks[0]["text"] = format!("{now}{t}").into();
            out.push(Delta::Text(t.to_string()));
        }
        for call in choice["delta"]["tool_calls"].as_array().into_iter().flatten() {
            let i = call["index"].as_u64().unwrap_or(0) as usize;
            if self.calls.len() <= i {
                self.calls.resize(i + 1, (String::new(), String::new()));
                self.json.resize(i + 1, String::new());
                out.push(Delta::ToolStart);
            }
            if let Some(id) = call["id"].as_str() {
                self.calls[i].0 = id.to_string();
            }
            if let Some(name) = call["function"]["name"].as_str() {
                self.calls[i].1.push_str(name);
            }
            self.json[i].push_str(call["function"]["arguments"].as_str().unwrap_or_default());
        }
        if choice["finish_reason"] == "tool_calls" {
            self.stop = Stop::Tools;
        }
        Ok(out)
    }

    fn finish(self) -> Step {
        let mut parts = Vec::new();
        for b in self.blocks {
            match b["type"].as_str() {
                Some("text") => {
                    let t = b["text"].as_str().unwrap_or_default();
                    if !t.is_empty() {
                        parts.push(Part::Text(t.to_string()));
                    }
                }
                Some("tool_use") => parts.push(Part::ToolUse {
                    id: b["id"].as_str().unwrap_or_default().to_string(),
                    name: b["name"].as_str().unwrap_or_default().to_string(),
                    input: b["input"].clone(),
                }),
                Some(_) if self.kind == Kind::Anthropic => parts.push(Part::Opaque(b)),
                _ => {}
            }
        }
        for (i, (id, name)) in self.calls.into_iter().enumerate() {
            let text = self.json[i].trim();
            let input = if text.is_empty() { json!({}) } else { serde_json::from_str(text).unwrap_or(json!({})) };
            let id = if id.is_empty() { format!("call_{i}") } else { id };
            parts.push(Part::ToolUse { id, name, input });
        }
        let has_tools = parts.iter().any(|p| matches!(p, Part::ToolUse { .. }));
        let stop = match self.stop {
            Stop::Declined => Stop::Declined,
            _ if has_tools => Stop::Tools,
            _ => Stop::Done,
        };
        Step { parts, stop }
    }
}

/// Server-sent events, as they arrive: the `data` of each complete event.
#[derive(Default)]
struct Sse {
    buf: Vec<u8>,
    data: String,
}

impl Sse {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data));
                }
            } else if let Some(d) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(d.strip_prefix(' ').unwrap_or(d));
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"{
        "default": "local/llava",
        "providers": [
            { "id": "anthropic", "kind": "anthropic", "api_key_env": "KEY",
              "models": [{ "id": "claude-opus-5-5", "label": "Claude Opus 5.5", "effort": "low", "fallbacks": true }] },
            { "id": "local", "kind": "openai", "base_url": "http://ollama:11434/v1/", "models": [{ "id": "llava" }] }
        ]
    }"#;

    #[test]
    fn reads_the_configuration() {
        let ai = Ai::parse(CONFIG, |k| (k == "KEY").then(|| "sk-test".to_string())).unwrap();
        let keys: Vec<String> = ai.list().into_iter().map(|m| m.id).collect();
        assert_eq!(keys, ["anthropic/claude-opus-5-5", "local/llava"]);
        assert_eq!(ai.get("local/llava").unwrap().label, "llava", "the id when there is no label");
        assert_eq!(ai.get("local/llava").unwrap().provider.base_url, "http://ollama:11434/v1");
        assert_eq!(ai.pick(None).unwrap().key, "local/llava");
        assert_eq!(ai.pick(Some("anthropic/claude-opus-5-5")).unwrap().key, "anthropic/claude-opus-5-5");
        assert_eq!(ai.pick(Some("gone/model")).unwrap().key, "local/llava", "a model no longer set up");
        assert!(ai.handwriting().is_none());
        let with = CONFIG.replace("\"default\"", "\"handwriting\": \"anthropic/claude-opus-5-5\", \"default\"");
        let ai = Ai::parse(&with, |_| Some("k".into())).unwrap();
        assert_eq!(ai.handwriting().unwrap().key, "anthropic/claude-opus-5-5");
        let wrong = CONFIG.replace("\"default\"", "\"handwriting\": \"nope/x\", \"default\"");
        assert!(Ai::parse(&wrong, |_| Some("k".into())).is_err());
    }

    #[test]
    fn bad_configurations_are_refused() {
        let wrong_default = CONFIG.replace("local/llava\"", "local/nope\"");
        assert!(Ai::parse(&wrong_default, |_| Some("k".into())).err().unwrap().contains("default"));
        let bare_default = CONFIG.replace("\"local/llava\"", "\"llava\"");
        assert!(Ai::parse(&bare_default, |_| Some("k".into())).err().unwrap().contains("did you mean local/llava?"));
        assert!(Ai::parse("{", |_| None).is_err());
        assert!(Ai::parse("{}", |_| None).unwrap().pick(None).is_none(), "no models");
    }

    #[test]
    fn providers_without_their_key_are_left_out() {
        let ai = Ai::parse(CONFIG, |_| None).unwrap();
        assert_eq!(ai.list().len(), 1);
        assert!(ai.skipped[0].contains("KEY is not set"));
        // The default being one of the left-out models: the first one there.
        let anthropic_default = CONFIG.replace("local/llava\"", "anthropic/claude-opus-5-5\"");
        let ai = Ai::parse(&anthropic_default, |_| None).unwrap();
        assert_eq!(ai.default_key().as_deref(), Some("local/llava"));
        let only_keyed = r#"{"providers": [{ "id": "a", "kind": "anthropic", "api_key_env": "KEY", "models": [{ "id": "m" }] }]}"#;
        assert!(Ai::parse(only_keyed, |_| Some(String::new())).unwrap().list().is_empty(), "an empty key is no key");
    }

    fn conversation() -> Vec<Message> {
        vec![
            Message::text(Role::User, "q1"),
            Message::text(Role::Assistant, "a1"),
            Message::user(vec![Part::Image("AAAA".into()), Part::Text("now".into())]),
            Message {
                role: Role::Assistant,
                parts: vec![
                    Part::Opaque(json!({ "type": "thinking", "thinking": "hm", "signature": "s" })),
                    Part::Text("Looking.".into()),
                    Part::ToolUse { id: "t1".into(), name: "search_notes".into(), input: json!({ "query": "x" }) },
                ],
            },
            Message::user(vec![Part::ToolResult { id: "t1".into(), content: "found".into(), is_error: false }]),
        ]
    }

    fn tool() -> Tool {
        Tool { name: "search_notes", description: "Search.", schema: json!({ "type": "object" }) }
    }

    #[test]
    fn requests_carry_images_history_and_tools() {
        let ai = Ai::parse(CONFIG, |_| Some("k".into())).unwrap();
        let messages = conversation();
        let tools = [tool()];
        let request = Request { system: "sys", messages: &messages, tools: &tools, no_tools: false };
        let a = anthropic_body(ai.get("anthropic/claude-opus-5-5").unwrap(), &request);
        assert_eq!(a["system"], "sys");
        assert_eq!(a["output_config"]["effort"], "low");
        assert_eq!(a["messages"][1]["content"][0]["text"], "a1");
        assert_eq!(a["messages"][2]["content"][0]["source"]["data"], "AAAA");
        assert_eq!(a["messages"][3]["content"][0]["signature"], "s", "thinking goes back as it came");
        assert_eq!(a["messages"][3]["content"][2]["name"], "search_notes");
        assert_eq!(a["messages"][4]["content"][0]["tool_use_id"], "t1");
        assert_eq!(a["tools"][0]["input_schema"]["type"], "object");
        assert!(a.get("tool_choice").is_none());
        let last = Request { no_tools: true, ..request };
        assert_eq!(anthropic_body(ai.get("anthropic/claude-opus-5-5").unwrap(), &last)["tool_choice"]["type"], "none");

        let request = Request { system: "sys", messages: &messages, tools: &tools, no_tools: false };
        let o = openai_body(ai.get("local/llava").unwrap(), &request);
        assert_eq!(o["messages"][0]["role"], "system");
        assert_eq!(o["messages"][1]["content"], "q1");
        assert_eq!(o["messages"][3]["content"][0]["image_url"]["url"], "data:image/png;base64,AAAA");
        assert_eq!(o["messages"][4]["content"], "Looking.");
        assert_eq!(o["messages"][4]["tool_calls"][0]["function"]["arguments"], r#"{"query":"x"}"#);
        assert_eq!((&o["messages"][5]["role"], &o["messages"][5]["tool_call_id"]), (&json!("tool"), &json!("t1")));
        assert_eq!(o["tools"][0]["function"]["name"], "search_notes");
        assert_eq!(o["max_tokens"], 4096);
        assert!(o.get("max_completion_tokens").is_none() && o.get("reasoning_effort").is_none());
        let openai = r#"{"providers": [{ "id": "openai", "kind": "openai", "models": [{ "id": "m", "effort": "low" }] }]}"#;
        let ai = Ai::parse(openai, |_| None).unwrap();
        let o = openai_body(ai.get("openai/m").unwrap(), &request);
        assert_eq!((&o["max_completion_tokens"], &o["reasoning_effort"]), (&json!(4096), &json!("low")));
        assert!(o.get("max_tokens").is_none());
    }

    #[test]
    fn events_are_split() {
        let mut sse = Sse::default();
        assert!(sse.push(b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",").is_empty());
        let events = sse.push(b"\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\r\n\r\ndata: [DONE]\n\n");
        assert_eq!(events.len(), 2);
        assert!(events[0].contains("text_delta") && events[1] == "[DONE]");
    }

    fn feed(kind: Kind, events: &[&str]) -> (Vec<Delta>, Reply) {
        let mut reply = Reply::new(kind);
        let deltas = events.iter().flat_map(|e| reply.event(e).unwrap()).collect();
        (deltas, reply)
    }

    #[test]
    fn anthropic_replies_are_put_together() {
        let (deltas, reply) = feed(
            Kind::Anthropic,
            &[
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hm"}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Let me "}}"#,
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"look."}}"#,
                r#"{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"read_note","input":{}}}"#,
                r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"id\": \"ab"}}"#,
                r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"c\"}"}}"#,
                r#"{"type":"content_block_stop","index":2}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
                r#"{"type":"message_stop"}"#,
            ],
        );
        assert_eq!(deltas, [Delta::Text("Let me ".into()), Delta::Text("look.".into()), Delta::ToolStart]);
        assert!(reply.ended);
        let step = reply.finish();
        assert_eq!(step.stop, Stop::Tools);
        assert_eq!(step.parts[0], Part::Opaque(json!({ "type": "thinking", "thinking": "hm", "signature": "sig" })));
        assert_eq!(step.parts[1], Part::Text("Let me look.".into()));
        assert_eq!(step.parts[2], Part::ToolUse { id: "t1".into(), name: "read_note".into(), input: json!({ "id": "abc" }) });

        let (_, reply) = feed(Kind::Anthropic, &[r#"{"type":"message_delta","delta":{"stop_reason":"refusal"}}"#]);
        assert_eq!(reply.finish().stop, Stop::Declined);
        assert!(Reply::new(Kind::Anthropic).event(r#"{"type":"error","error":{"message":"overloaded"}}"#).is_err());
    }

    #[test]
    fn openai_replies_are_put_together() {
        let (deltas, reply) = feed(
            Kind::Openai,
            &[
                r#"{"choices":[{"delta":{"content":"yo"}}]}"#,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"search_notes","arguments":"{\"qu"}}]}}]}"#,
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"ery\":\"x\"}"}}]}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
                "[DONE]",
            ],
        );
        assert_eq!(deltas, [Delta::Text("yo".into()), Delta::ToolStart]);
        assert!(reply.ended);
        let step = reply.finish();
        assert_eq!(step.stop, Stop::Tools);
        assert_eq!(step.parts[1], Part::ToolUse { id: "c1".into(), name: "search_notes".into(), input: json!({ "query": "x" }) });
    }

    /// A fake Anthropic API answering each request with the next of `replies`
    /// (events), and the requests it got.
    async fn fake_api(replies: Vec<Vec<Value>>) -> (String, Arc<std::sync::Mutex<Vec<Value>>>) {
        let got = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let g = got.clone();
        let app = axum::Router::new().route(
            "/v1/messages",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let (g, replies) = (g.clone(), replies.clone());
                async move {
                    let n = {
                        let mut g = g.lock().unwrap();
                        g.push(body);
                        g.len() - 1
                    };
                    let sse: String = replies[n.min(replies.len() - 1)].iter().map(|e| format!("data: {e}\n\n")).collect();
                    ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], sse)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), got)
    }

    fn text_reply(text: &str) -> Vec<Value> {
        vec![
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": text } }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
            json!({ "type": "message_stop" }),
        ]
    }

    #[tokio::test]
    async fn conversations_run_tools_until_answered() {
        let mut first = text_reply("Checking.");
        first.truncate(2);
        first.extend([
            json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "t1", "name": "search_notes", "input": {} } }),
            json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "{\"query\":\"vex\"}" } }),
            json!({ "type": "content_block_stop", "index": 1 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" } }),
            json!({ "type": "message_stop" }),
        ]);
        let (url, got) = fake_api(vec![first, text_reply("Vex is a rogue.")]).await;
        let config = format!(r#"{{"providers":[{{"id":"a","kind":"anthropic","base_url":"{url}","models":[{{"id":"m"}}]}}]}}"#);
        let ai = Ai::parse(&config, |_| None).unwrap();
        let model = ai.get("a/m").unwrap().clone();
        let run = |name: String, input: Value| {
            Box::pin(async move { Ok(format!("{name} found {}", input["query"])) }) as BoxFuture<'static, Result<String, String>>
        };
        let (tx, mut rx) = mpsc::channel(64);
        let tools = [tool()];
        ai.converse(&model, "sys", vec![Message::text(Role::User, "Who is Vex?")], &tools, &run, tx).await.unwrap();
        let mut said = Vec::new();
        while let Ok(s) = rx.try_recv() {
            said.push(s);
        }
        assert_eq!(
            said,
            [
                Said::Aside("Checking.".into()),
                Said::Tool { name: "search_notes".into(), input: json!({ "query": "vex" }) },
                Said::Text("Vex is a rogue.".into()),
            ]
        );
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[1]["messages"][1]["content"][1]["id"], "t1", "the tool use goes back");
        assert_eq!(got[1]["messages"][2]["content"][0]["content"], "search_notes found \"vex\"");
    }

    #[tokio::test]
    async fn the_last_round_may_not_use_tools() {
        let tool_use = vec![
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "t", "name": "search_notes", "input": {} } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" } }),
            json!({ "type": "message_stop" }),
        ];
        let mut replies = vec![tool_use; MAX_ROUNDS - 1];
        replies.push(text_reply("Done."));
        let (url, got) = fake_api(replies).await;
        let config = format!(r#"{{"providers":[{{"id":"a","kind":"anthropic","base_url":"{url}","models":[{{"id":"m"}}]}}]}}"#);
        let ai = Ai::parse(&config, |_| None).unwrap();
        let model = ai.get("a/m").unwrap().clone();
        let run = |_: String, _: Value| Box::pin(async { Err("nothing".to_string()) }) as BoxFuture<'static, Result<String, String>>;
        let (tx, mut rx) = mpsc::channel(256);
        let tools = [tool()];
        ai.converse(&model, "sys", vec![Message::text(Role::User, "q")], &tools, &run, tx).await.unwrap();
        let got = got.lock().unwrap();
        assert_eq!(got.len(), MAX_ROUNDS);
        assert!(got[MAX_ROUNDS - 2].get("tool_choice").is_none());
        assert_eq!(got[MAX_ROUNDS - 1]["tool_choice"]["type"], "none");
        assert_eq!(got[1]["messages"][2]["content"][0]["is_error"], true, "a failed tool is an error result");
        let mut last = None;
        while let Ok(s) = rx.try_recv() {
            last = Some(s);
        }
        assert_eq!(last, Some(Said::Text("Done.".into())));
    }
}
