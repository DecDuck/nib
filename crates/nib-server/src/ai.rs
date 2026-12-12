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
//! ...). Either way the model has to read images. Replies are streamed.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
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

/// An earlier question and its reply.
pub struct Turn {
    pub user: String,
    pub assistant: String,
}

/// What a model is asked: instructions, earlier turns, and the new message
/// (text and one PNG image, base64).
pub struct Prompt<'a> {
    pub system: &'a str,
    pub history: &'a [Turn],
    pub text: &'a str,
    pub png_base64: &'a str,
}

/// The models the server can ask.
pub struct Ai {
    models: Vec<Model>,
    default: Option<String>,
    /// Providers left out because their key isn't set, as messages.
    pub skipped: Vec<String>,
    http: reqwest::Client,
}

impl Default for Ai {
    fn default() -> Self {
        Ai { models: Vec::new(), default: None, skipped: Vec::new(), http: http_client() }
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
        Ok(Ai { models, default, skipped, http: http_client() })
    }

    pub fn list(&self) -> Vec<AiModel> {
        self.models.iter().map(|m| AiModel { id: m.key.clone(), label: m.label.clone() }).collect()
    }

    /// The configured default: as set, or else the first model.
    pub fn default_key(&self) -> Option<String> {
        self.default.clone().or_else(|| self.models.first().map(|m| m.key.clone()))
    }

    pub fn get(&self, key: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.key == key)
    }

    /// `preferred` if it is still set up, else the default.
    pub fn pick(&self, preferred: Option<&str>) -> Option<&Model> {
        preferred.and_then(|k| self.get(k)).or_else(|| self.default_key().and_then(|k| self.get(&k)))
    }

    /// Ask `model`, sending the reply's text to `out` as it comes (`out` is
    /// dropped at the end). Returns once the reply is complete, or with why
    /// it isn't (also when `out` is closed: no one is reading).
    pub async fn stream(&self, model: &Model, prompt: &Prompt<'_>, out: mpsc::Sender<String>) -> Result<(), String> {
        let p = &model.provider;
        let request = match p.kind {
            Kind::Anthropic => {
                let mut body = anthropic_body(model, prompt);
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
                r.json(&openai_body(model, prompt))
            }
        };
        let response = request.send().await.map_err(|e| format!("{}: {e}", model.key))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let detail: String = body.chars().take(400).collect();
            return Err(format!("{} answered {status}: {detail}", model.key));
        }
        let mut sse = Sse::default();
        let mut bytes = response.bytes_stream();
        let mut wrote = false;
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.map_err(|e| format!("{}: {e}", model.key))?;
            for data in sse.push(&chunk) {
                let event = match p.kind {
                    Kind::Anthropic => anthropic_event(&data),
                    Kind::Openai => openai_event(&data),
                };
                match event {
                    Event::Text(t) if !t.is_empty() => {
                        wrote = true;
                        out.send(t).await.map_err(|_| "the reply was no longer wanted".to_string())?;
                    }
                    Event::Text(_) | Event::Other => {}
                    Event::Done => return Ok(()),
                    Event::Declined if !wrote => return Err(format!("{} declined to answer", model.key)),
                    Event::Declined => return Ok(()),
                    Event::Error(e) => return Err(format!("{}: {e}", model.key)),
                }
            }
        }
        // Anthropic ends with message_stop, OpenAI with [DONE]; but a
        // stream that just ends after some text is taken as complete.
        if wrote { Ok(()) } else { Err(format!("{} sent no reply", model.key)) }
    }
}

fn http_client() -> reqwest::Client {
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

fn anthropic_body(model: &Model, prompt: &Prompt) -> Value {
    let mut messages: Vec<Value> = Vec::new();
    for t in prompt.history {
        messages.push(json!({ "role": "user", "content": t.user }));
        messages.push(json!({ "role": "assistant", "content": t.assistant }));
    }
    messages.push(json!({
        "role": "user",
        "content": [
            { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": prompt.png_base64 } },
            { "type": "text", "text": prompt.text },
        ],
    }));
    let mut body = json!({
        "model": model.id,
        "max_tokens": model.max_tokens,
        "stream": true,
        "system": prompt.system,
        "messages": messages,
    });
    if let Some(effort) = &model.effort {
        body["output_config"] = json!({ "effort": effort });
    }
    body
}

/// OpenAI's own API, the default `base_url` for an `openai` provider.
const OPENAI: &str = "https://api.openai.com/v1";

fn openai_body(model: &Model, prompt: &Prompt) -> Value {
    let mut messages = vec![json!({ "role": "system", "content": prompt.system })];
    for t in prompt.history {
        messages.push(json!({ "role": "user", "content": t.user }));
        messages.push(json!({ "role": "assistant", "content": t.assistant }));
    }
    messages.push(json!({
        "role": "user",
        "content": [
            { "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{}", prompt.png_base64) } },
            { "type": "text", "text": prompt.text },
        ],
    }));
    let mut body = json!({ "model": model.id, "stream": true, "messages": messages });
    // OpenAI's own API refuses `max_tokens` for its reasoning models; other
    // servers with this API know only `max_tokens`.
    let limit = if model.provider.base_url.starts_with(OPENAI) { "max_completion_tokens" } else { "max_tokens" };
    body[limit] = model.max_tokens.into();
    if let Some(effort) = &model.effort {
        body["reasoning_effort"] = effort.as_str().into();
    }
    body
}

#[derive(Debug, PartialEq)]
enum Event {
    Text(String),
    Done,
    /// The model refused (Anthropic's `refusal` stop reason).
    Declined,
    Error(String),
    Other,
}

fn anthropic_event(data: &str) -> Event {
    let Ok(v) = serde_json::from_str::<Value>(data) else { return Event::Other };
    match v["type"].as_str() {
        Some("content_block_delta") if v["delta"]["type"] == "text_delta" => {
            Event::Text(v["delta"]["text"].as_str().unwrap_or_default().to_string())
        }
        Some("message_delta") if v["delta"]["stop_reason"] == "refusal" => Event::Declined,
        Some("message_stop") => Event::Done,
        Some("error") => Event::Error(v["error"]["message"].as_str().unwrap_or("an error").to_string()),
        _ => Event::Other,
    }
}

fn openai_event(data: &str) -> Event {
    if data.trim() == "[DONE]" {
        return Event::Done;
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else { return Event::Other };
    if let Some(e) = v.get("error") {
        return Event::Error(e["message"].as_str().unwrap_or("an error").to_string());
    }
    match v["choices"][0]["delta"]["content"].as_str() {
        Some(t) => Event::Text(t.to_string()),
        None => Event::Other,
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

    #[test]
    fn requests_carry_the_image_and_history() {
        let ai = Ai::parse(CONFIG, |_| Some("k".into())).unwrap();
        let history = [Turn { user: "q1".into(), assistant: "a1".into() }];
        let prompt = Prompt { system: "sys", history: &history, text: "now", png_base64: "AAAA" };
        let a = anthropic_body(ai.get("anthropic/claude-opus-5-5").unwrap(), &prompt);
        assert_eq!(a["system"], "sys");
        assert_eq!(a["output_config"]["effort"], "low");
        assert_eq!(a["messages"][1]["content"], "a1");
        assert_eq!(a["messages"][2]["content"][0]["source"]["data"], "AAAA");
        let o = openai_body(ai.get("local/llava").unwrap(), &prompt);
        assert_eq!(o["messages"][0]["role"], "system");
        assert_eq!(o["messages"][3]["content"][0]["image_url"]["url"], "data:image/png;base64,AAAA");
        assert_eq!(o["max_tokens"], 4096);
        assert!(o.get("max_completion_tokens").is_none() && o.get("reasoning_effort").is_none());
        let openai = r#"{"providers": [{ "id": "openai", "kind": "openai", "models": [{ "id": "m", "effort": "low" }] }]}"#;
        let ai = Ai::parse(openai, |_| None).unwrap();
        let o = openai_body(ai.get("openai/m").unwrap(), &prompt);
        assert_eq!((&o["max_completion_tokens"], &o["reasoning_effort"]), (&json!(4096), &json!("low")));
        assert!(o.get("max_tokens").is_none());
    }

    #[test]
    fn events_are_split_and_read() {
        let mut sse = Sse::default();
        assert!(sse.push(b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",").is_empty());
        let events = sse.push(b"\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\r\n\r\ndata: [DONE]\n\n");
        assert_eq!(events.len(), 2);
        assert_eq!(anthropic_event(&events[0]), Event::Text("Hi".into()));
        assert_eq!(openai_event(&events[1]), Event::Done);
        assert_eq!(openai_event(r#"{"choices":[{"delta":{"content":"yo"}}]}"#), Event::Text("yo".into()));
        assert_eq!(anthropic_event(r#"{"type":"message_delta","delta":{"stop_reason":"refusal"}}"#), Event::Declined);
        assert_eq!(anthropic_event(r#"{"type":"message_stop"}"#), Event::Done);
    }
}
