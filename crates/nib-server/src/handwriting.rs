//! Handwriting to text, for the tablet's write-to-search fields (the Outline
//! app's): the pen's strokes come in, the text goes back.
//!
//! - **MyScript** (its iink cloud, `MYSCRIPT_APPLICATION_KEY` and
//!   `MYSCRIPT_HMAC_KEY` from developer.myscript.com, `MYSCRIPT_LANG`
//!   optional, default `en_US`) reads the strokes themselves, as reMarkable's
//!   own conversion does. The first 2,000 requests a month are free.
//! - Otherwise, or if MyScript fails, a **language model** reads a picture of
//!   the strokes: the AI configuration's `handwriting` model (best a small,
//!   cheap one), else its default. The picture is cropped to the writing, so
//!   it is a few hundred tokens.
//!
//! The request format is that of MyScript's own client (iinkTS,
//! `HTTPClientV2`): `POST https://cloud.myscript.com/api/v4.0/iink/recognize`
//! with the JSON body signed by HMAC-SHA512 (key: application key + HMAC
//! key, lower-case hex in the `hmac` header).

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use base64::Engine as _;
use oasgen::oasgen;
use serde_json::{Value, json};
use sha2::{Digest, Sha512};
use tokio::sync::mpsc;

use crate::ai::{Message, Part, Said};
use crate::auth::CurrentUser;
use crate::error::ApiError;
use crate::models::{HandwritingRequest, HandwritingStroke, HandwritingText};
use crate::state::AppState;

const MYSCRIPT_URL: &str = "https://cloud.myscript.com/api/v4.0/iink/recognize";
/// Most points taken, in all strokes.
const MAX_POINTS: usize = 20_000;
/// Space around the writing in the picture a model reads, in its pixels.
const MARGIN: f32 = 24.0;
/// The picture's longest side at most.
const MAX_SIDE: f32 = 1600.0;

const READ: &str = "\
You transcribe handwriting. The image shows a few words or a short question written by hand with a pen. Reply with \
exactly the text written, nothing else: no quotes, no explanation. Keep the writer's spelling of names. If you can't \
read a word, give your best guess.";

/// MyScript's iink cloud.
pub struct MyScript {
    application_key: String,
    hmac_key: String,
    lang: String,
    http: reqwest::Client,
}

impl MyScript {
    /// From `MYSCRIPT_APPLICATION_KEY`, `MYSCRIPT_HMAC_KEY` and `MYSCRIPT_LANG`:
    /// none without both keys.
    pub fn from_env() -> Option<Self> {
        let var = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let application_key = var("MYSCRIPT_APPLICATION_KEY")?;
        let hmac_key = var("MYSCRIPT_HMAC_KEY")?;
        let lang = var("MYSCRIPT_LANG").unwrap_or_else(|| "en_US".into());
        Some(MyScript { application_key, hmac_key, lang, http: crate::ai::http_client() })
    }

    pub fn lang(&self) -> &str {
        &self.lang
    }

    /// The text written in `strokes` (`dpi` dots to the inch).
    pub async fn recognize(&self, strokes: &[HandwritingStroke], dpi: f32) -> Result<String, String> {
        let body = myscript_body(strokes, dpi, &self.lang).to_string();
        let signature = hmac_sha512(format!("{}{}", self.application_key, self.hmac_key).as_bytes(), body.as_bytes());
        let response = self
            .http
            .post(MYSCRIPT_URL)
            .header("Accept", "text/plain")
            .header("Content-Type", "application/json")
            .header("applicationKey", &self.application_key)
            .header("hmac", hex(&signature))
            .body(body)
            .timeout(Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| format!("MyScript can't be reached: {e}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["message"].as_str().map(String::from))
                .unwrap_or_else(|| text.chars().take(300).collect());
            return Err(format!("MyScript answered {status}: {message}"));
        }
        Ok(myscript_text(&text))
    }
}

/// The request for `strokes`: positions in the tablet's pixels, which
/// `scaleX` and `scaleY` turn into millimetres.
fn myscript_body(strokes: &[HandwritingStroke], dpi: f32, lang: &str) -> Value {
    let mm = 25.4 / dpi.max(1.0);
    let strokes: Vec<Value> = strokes
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let mut stroke = json!({ "id": format!("s{i}"), "pointerType": "PEN", "x": s.x, "y": s.y });
            if s.t.len() == s.x.len() {
                stroke["t"] = json!(s.t);
            }
            stroke
        })
        .collect();
    json!({
        "configuration": {
            "lang": lang,
            "text": { "mimeTypes": ["text/plain"], "guides": { "enable": false } },
            "export": { "jiix": { "bounding-box": false, "strokes": false, "text": { "chars": false, "words": false } } },
        },
        "scaleX": mm,
        "scaleY": mm,
        "contentType": "Text",
        "strokes": strokes,
    })
}

/// MyScript's answer as text: plain, or a JIIX export's label if that is
/// what came.
fn myscript_text(body: &str) -> String {
    match serde_json::from_str::<Value>(body) {
        Ok(v) if v.is_object() => {
            let labels: Vec<&str> = v["elements"].as_array().into_iter().flatten().filter_map(|e| e["label"].as_str()).collect();
            if labels.is_empty() { v["label"].as_str().unwrap_or_default().to_string() } else { labels.join("\n") }
        }
        _ => body.to_string(),
    }
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
}

fn hmac_sha512(key: &[u8], message: &[u8]) -> Vec<u8> {
    const BLOCK: usize = 128;
    let mut k = if key.len() > BLOCK { Sha512::digest(key).to_vec() } else { key.to_vec() };
    k.resize(BLOCK, 0);
    let pad = |byte: u8| k.iter().map(|b| b ^ byte).collect::<Vec<u8>>();
    let inner = Sha512::new().chain_update(pad(0x36)).chain_update(message).finalize();
    Sha512::new().chain_update(pad(0x5c)).chain_update(inner).finalize().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A picture of `strokes`, cropped to them, black on white, as a PNG.
pub fn picture(strokes: &[HandwritingStroke]) -> Result<Vec<u8>, String> {
    let pts = || strokes.iter().flat_map(|s| s.x.iter().zip(&s.y));
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (&x, &y) in pts() {
        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
    }
    if x0 > x1 {
        return Err("nothing was written".into());
    }
    let scale = (MAX_SIDE / (x1 - x0).max(y1 - y0).max(1.0)).min(1.0);
    let w = ((x1 - x0) * scale + 2.0 * MARGIN).ceil() as u32;
    let h = ((y1 - y0) * scale + 2.0 * MARGIN).ceil() as u32;
    let mut img = nib_render::preview::Rgb::white(w, h);
    let r = 2.5_f32;
    let mut dot = |cx: f32, cy: f32| {
        let (ix0, ix1) = ((cx - r).floor().max(0.0) as u32, ((cx + r).ceil() as u32).min(w - 1));
        let (iy0, iy1) = ((cy - r).floor().max(0.0) as u32, ((cy + r).ceil() as u32).min(h - 1));
        for y in iy0..=iy1 {
            for x in ix0..=ix1 {
                let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                if dx * dx + dy * dy <= r * r {
                    let i = ((y * w + x) * 3) as usize;
                    img.data[i..i + 3].copy_from_slice(&[0, 0, 0]);
                }
            }
        }
    };
    let at = |x: f32, y: f32| ((x - x0) * scale + MARGIN, (y - y0) * scale + MARGIN);
    for s in strokes {
        let points: Vec<(f32, f32)> = s.x.iter().zip(&s.y).map(|(&x, &y)| at(x, y)).collect();
        if let Some(&(x, y)) = points.first() {
            dot(x, y);
        }
        for pair in points.windows(2) {
            let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
            let steps = ((bx - ax).hypot(by - ay) / 1.0).ceil().max(1.0) as usize;
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                dot(ax + (bx - ax) * t, ay + (by - ay) * t);
            }
        }
    }
    img.png().map_err(|e| e.to_string())
}

/// Read the strokes with a language model.
async fn by_model(state: &AppState, user: uuid::Uuid, strokes: &[HandwritingStroke]) -> Result<(String, String), ApiError> {
    let ai = &state.ai;
    let preferred = crate::ask::chosen(state, user).await?;
    let model = ai
        .handwriting()
        .or_else(|| ai.pick(preferred.as_deref()))
        .cloned()
        .ok_or_else(|| ApiError::Conflict("this server can't read handwriting: set up MyScript or an AI model".into()))?;
    let png = picture(strokes).map_err(ApiError::BadRequest)?;
    let image = base64::engine::general_purpose::STANDARD.encode(png);
    let messages = vec![Message::user(vec![Part::Image(image), Part::Text("Transcribe this.".into())])];
    let (tx, mut rx) = mpsc::channel(64);
    let run = |_: String, _: Value| {
        Box::pin(async { Err("there are no tools".to_string()) }) as futures::future::BoxFuture<'static, Result<String, String>>
    };
    let asking = ai.converse(&model, READ, messages, &[], &run, tx);
    let collecting = async {
        let mut text = String::new();
        while let Some(said) = rx.recv().await {
            if let Said::Text(t) = said {
                text.push_str(&t);
            }
        }
        text
    };
    let (result, text) = tokio::join!(asking, collecting);
    result.map_err(|e| ApiError::Conflict(format!("reading the handwriting: {e}")))?;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok((text.trim_matches('"').to_string(), model.key.clone()))
}

/// The text written by hand in `strokes` (tablet pixels, `dpi` to the
/// inch): by MyScript if it is set up, else (or if it fails) by a model.
#[oasgen(operation_id = "read_handwriting", tags("handwriting"))]
pub async fn read(
    State(state): State<AppState>,
    me: CurrentUser,
    Json(req): Json<HandwritingRequest>,
) -> Result<Json<HandwritingText>, ApiError> {
    let points: usize = req.strokes.iter().map(|s| s.x.len()).sum();
    if req.strokes.is_empty() || points == 0 {
        return Err(ApiError::BadRequest("nothing was written".into()));
    }
    if points > MAX_POINTS || req.strokes.iter().any(|s| s.x.len() != s.y.len()) {
        return Err(ApiError::BadRequest("the strokes don't add up".into()));
    }
    if let Some(myscript) = &state.myscript {
        match myscript.recognize(&req.strokes, req.dpi).await {
            Ok(text) => return Ok(Json(HandwritingText { text, engine: "myscript".into() })),
            Err(e) if state.ai.list().is_empty() => return Err(ApiError::Conflict(e)),
            Err(e) => eprintln!("nib-server: handwriting: {e}; reading it with a model instead"),
        }
    }
    let (text, engine) = by_model(&state, me.user.id, &req.strokes).await?;
    Ok(Json(HandwritingText { text, engine }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(pts: &[(f32, f32)]) -> HandwritingStroke {
        HandwritingStroke {
            x: pts.iter().map(|p| p.0).collect(),
            y: pts.iter().map(|p| p.1).collect(),
            t: (0..pts.len() as i64).map(|i| 1_700_000_000_000 + i * 10).collect(),
        }
    }

    #[test]
    fn hmac_matches_the_standard() {
        // RFC 4231, test case 2.
        let mac = hmac_sha512(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex(&mac),
            "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea2505549758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737"
        );
        // A key longer than the block is hashed first (RFC 4231, test case 6).
        let mac = hmac_sha512(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First");
        assert!(hex(&mac).starts_with("80b24263c7c1a3ebb71493c1dd7be8b4"));
    }

    #[test]
    fn requests_are_in_millimetres() {
        let body = myscript_body(&[stroke(&[(0.0, 0.0), (229.0, 10.0)])], 229.0, "en_GB");
        assert_eq!(body["contentType"], "Text");
        assert_eq!(body["configuration"]["lang"], "en_GB");
        assert_eq!(body["configuration"]["text"]["mimeTypes"][0], "text/plain");
        assert!((body["scaleX"].as_f64().unwrap() - 25.4 / 229.0).abs() < 1e-6);
        assert_eq!(body["strokes"][0]["x"][1], 229.0);
        assert_eq!(body["strokes"][0]["t"][1], 1_700_000_000_010_i64);
        assert_eq!(body["strokes"][0]["pointerType"], "PEN");
    }

    #[test]
    fn answers_are_read_as_text_or_jiix() {
        assert_eq!(myscript_text("Vex  Thornwood\n"), "Vex Thornwood");
        assert_eq!(myscript_text(r#"{"type":"Text","elements":[{"type":"Text","label":"the keep"}]}"#), "the keep");
        assert_eq!(myscript_text(r#"{"type":"Text","label":"gilded hand"}"#), "gilded hand");
    }

    #[test]
    fn pictures_are_cropped_to_the_writing() {
        let png = picture(&[stroke(&[(1000.0, 500.0), (1100.0, 540.0)])]).unwrap();
        // The IHDR chunk: width and height, big-endian, after the signature.
        let size = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!((size(16), size(20)), (100 + 48, 40 + 48));
        assert!(picture(&[]).is_err());
    }
}
