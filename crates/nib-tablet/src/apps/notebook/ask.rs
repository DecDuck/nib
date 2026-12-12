//! The Ask brush: write a question by hand, pause, and the reply is written
//! back under it, stroke by stroke, like handwriting.
//!
//! - Asking always happens on a layer of its own: the first Ask stroke adds
//!   one (unless the current layer is still empty), and questions and
//!   replies go there until another layer is picked.
//! - [`PAUSE`] after the last Ask stroke, the page as it shows (document page,
//!   ink and all) goes to the nib server as a picture, the question boxed in
//!   red (`POST /ask`, see nib-server's `ask.rs`), with the file's thread id:
//!   the server keeps the conversation, one per notebook or document.
//! - The reply streams back and is written in Hershey script (`script.rs`)
//!   from just under the question, at a writing pace, wet and fast; it dries
//!   with one quality refresh once done, like the pen's ink. It is ink like
//!   any other: saved with the page, erasable, selectable.
//! - Something wrong (not signed in, no model set up) is written the same
//!   way, in grey.
//!
//! Writing the reply is the one animation nib has: it is content, and the
//! user asked for it.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::file::Thread;
use super::script::{Pen, Writer};
use crate::apps::AppCx;
use crate::calls::{CallId, Fail, Parts};
use crate::drawing::LayerOp;
use crate::geom::DirtyRect;
use crate::ink::Pt;
use crate::pixel::Bgrx;

/// The Ask brush's place in `BRUSHES` (drawing.rs) and `Tools.brushes`.
pub const ASK_BRUSH: usize = 6;
/// How long the pen rests before the question is sent.
pub const PAUSE: Duration = Duration::from_secs(2);
/// Writing pace.
const STROKES_PER_SECOND: f32 = 40.0;
/// After waiting this long for text, writing restarts at its pace rather
/// than catching up in a burst.
const CATCH_UP: Duration = Duration::from_millis(150);
/// Page pixels per Hershey unit: 64 px lines, or the ruled page's 72.
const SCALE: f32 = 2.0;
const RULE: f32 = 72.0;
const RULE_TOP: f32 = 180.0;
/// Space kept clear at the page's edges.
const MARGIN: f32 = 60.0;
/// The narrowest column a reply is written in.
const MIN_COLUMN: f32 = 640.0;
const REPLY_R: f32 = 1.8;
const ERROR_INK: Bgrx = Bgrx::new(110, 110, 110);
const BOX: Bgrx = Bgrx::new(230, 0, 0);
const BOX_PAD: i32 = 14;
const BOX_LINE: i32 = 5;
/// The longest a reply may take to come.
const REPLY_TIMEOUT: Duration = Duration::from_secs(300);

enum Event {
    Text(String),
    Done(Result<(), Fail>),
}

/// What the page is, for the question.
pub struct Context<'a> {
    pub thread: Thread,
    /// The file's name.
    pub document: &'a str,
    /// Documents: the page, from 0.
    pub page: Option<usize>,
    /// Write on the ruled page's lines.
    pub ruled: bool,
}

/// A reply being written.
struct Reply {
    writer: Writer,
    color: Bgrx,
    queue: VecDeque<Vec<Pt>>,
    next_at: Instant,
    /// The text has all come.
    ended: bool,
}

#[derive(Default)]
pub struct Ask {
    /// The question so far: its page area (min x, min y, max x, max y).
    question: Option<(f32, f32, f32, f32)>,
    color: Option<Bgrx>,
    send_at: Option<Instant>,
    /// A pen stroke with the Ask brush is being written.
    stroking: bool,
    call: Option<CallId>,
    inbox: Rc<RefCell<Vec<Event>>>,
    reply: Option<Reply>,
    /// The layer asking happens on, once it has one.
    layer: Option<usize>,
}

impl Ask {
    /// Forget everything in progress (another file opened).
    pub fn reset(&mut self, cx: &AppCx) {
        if let Some(id) = self.call.take() {
            cx.cloud().cancel(id);
        }
        *self = Ask::default();
    }

    /// Layers were changed by hand: the next question gets its own again.
    pub fn layers_changed(&mut self) {
        self.layer = None;
    }

    /// Pen down with the Ask brush: on to the asking layer first.
    pub fn before_stroke(&mut self, cx: &mut AppCx) {
        let current = cx.ink.layers().1;
        if self.layer != Some(current) {
            if !cx.ink.current_layer_empty() {
                cx.ink.layer_op(LayerOp::Add, cx.panel, cx.stride, cx.updates);
            }
            self.layer = Some(cx.ink.layers().1);
        }
        self.send_at = None;
    }

    /// After pen down with the Ask brush: whether a stroke started.
    pub fn started(&mut self, cx: &AppCx) {
        self.stroking = cx.ink.pen_busy();
    }

    /// Pen up: the stroke joins the question, sent after [`PAUSE`].
    pub fn after_stroke(&mut self, cx: &AppCx, color: Bgrx, now: Instant) {
        if !std::mem::take(&mut self.stroking) {
            return;
        }
        let Some(a) = cx.ink.last_stroke_area() else { return };
        let (dx, dy) = cx.ink.page_offset(cx.host.canvas_origin());
        let (x0, y0, x1, y1) = (a.x as f32 - dx, a.y as f32 - dy, a.right() as f32 - dx, a.bottom() as f32 - dy);
        self.question = Some(match self.question {
            Some(q) => (q.0.min(x0), q.1.min(y0), q.2.max(x1), q.3.max(y1)),
            None => (x0, y0, x1, y1),
        });
        self.color = Some(color);
        self.send_at = Some(now + PAUSE);
    }

    /// The question is due, and nothing else is being asked or written.
    pub fn due(&self, now: Instant, pen_busy: bool) -> bool {
        self.send_at.is_some_and(|t| now >= t) && !pen_busy && self.call.is_none() && self.reply.is_none()
    }

    /// Send the question: a picture of the page with it boxed.
    pub fn send(&mut self, cx: &mut AppCx, page: Context) {
        self.send_at = None;
        let Some(q) = self.question.take() else { return };
        let color = self.color.take().unwrap_or(Bgrx::new(0, 0, 0));
        let canvas = cx.ink.canvas();
        let (dx, dy) = cx.ink.page_offset(cx.host.canvas_origin());
        let boxed = DirtyRect::from_bounds(q.0 + dx, q.1 + dy, q.2 + dx, q.3 + dy);
        let shot = capture(cx.panel, cx.stride, canvas, boxed);

        // The reply goes under the question, in a column at least
        // MIN_COLUMN wide.
        let right = canvas.w as f32 - MARGIN;
        let left = q.0.min(right - MIN_COLUMN).max(MARGIN);
        let pen = if page.ruled {
            let scale = RULE / 32.0;
            let k = ((q.3 + 20.0 * scale - RULE_TOP) / RULE).ceil().max(0.0);
            Pen { left, right, x: left, baseline: RULE_TOP + k * RULE, scale, r: REPLY_R }
        } else {
            Pen { left, right, x: left, baseline: q.3 + 30.0 * SCALE, scale: SCALE, r: REPLY_R }
        };
        self.reply = Some(Reply { writer: Writer::new(pen), color, queue: VecDeque::new(), next_at: Instant::now(), ended: false });

        let body = serde_json::json!({
            "thread": thread_id(&page.thread),
            "document": page.document,
            "page": page.page,
        });
        let (texts, done) = (self.inbox.clone(), self.inbox.clone());
        let id = cx.cloud().stream(
            move |client, parts: Parts<String>| ask(client, body, shot, parts),
            move |t| texts.borrow_mut().push(Event::Text(t)),
            move |r| done.borrow_mut().push(Event::Done(r)),
        );
        self.call = Some(id);
    }

    /// Once per loop turn: take what came, and write what is due.
    pub fn tick(&mut self, cx: &mut AppCx, now: Instant) {
        let events = std::mem::take(&mut *self.inbox.borrow_mut());
        for e in events {
            let Some(reply) = &mut self.reply else { break };
            match e {
                Event::Text(t) => reply.queue.extend(reply.writer.push(&t)),
                Event::Done(result) => {
                    self.call = None;
                    reply.queue.extend(reply.writer.finish());
                    if let Err(fail) = result {
                        // Under what was written, in grey.
                        if reply.writer.pen.x > reply.writer.pen.left {
                            reply.writer.pen.new_line();
                        }
                        reply.color = ERROR_INK;
                        reply.queue.extend(reply.writer.push(&format!("(Couldn't ask: {})", why(&fail))));
                        reply.queue.extend(reply.writer.finish());
                    }
                    reply.ended = true;
                }
            }
        }
        let Some(reply) = &mut self.reply else { return };
        if cx.ink.pen_busy() {
            return;
        }
        if reply.next_at + CATCH_UP < now {
            reply.next_at = now;
        }
        let origin = cx.host.canvas_origin();
        let step = Duration::from_secs_f32(1.0 / STROKES_PER_SECOND);
        while reply.next_at <= now
            && let Some(stroke) = reply.queue.pop_front()
        {
            cx.ink.write_stroke(&stroke, reply.color, origin, now, cx.panel, cx.stride, cx.updates);
            reply.next_at += step;
        }
        if reply.ended && reply.queue.is_empty() {
            self.reply = None;
        }
    }
}

/// What went wrong, as the reply says it.
fn why(fail: &Fail) -> String {
    match fail {
        Fail::SignedOut => "this tablet isn't signed in to a nib server. Sign in under Settings, Sync & account".into(),
        Fail::Unreachable(_) => "the nib server can't be reached".into(),
        Fail::NotFound => "this nib server can't answer questions. It may need updating".into(),
        Fail::Server(m) => m.trim_end_matches('.').to_string(),
    }
}

/// A new thread id: random (a version 4 UUID).
pub fn new_thread() -> Thread {
    use std::hash::{BuildHasher, Hasher};
    let mut id = [0u8; 16];
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    for (i, half) in id.chunks_mut(8).enumerate() {
        // Each RandomState is seeded from the OS's randomness.
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(time);
        h.write_usize(i);
        half.copy_from_slice(&h.finish().to_le_bytes());
    }
    id[6] = (id[6] & 0x0f) | 0x40;
    id[8] = (id[8] & 0x3f) | 0x80;
    id
}

/// `thread` as a UUID string.
fn thread_id(thread: &Thread) -> String {
    let hex: String = thread.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// The canvas as it shows, RGB, with a red box around `question` (panel
/// pixels): (width, height, pixels).
fn capture(panel: &[Bgrx], stride: usize, canvas: DirtyRect, question: DirtyRect) -> (u32, u32, Vec<u8>) {
    let (w, h) = (canvas.w as usize, canvas.h as usize);
    let mut rgb = Vec::with_capacity(w * h * 3);
    for y in canvas.y as usize..canvas.bottom() as usize {
        for p in &panel[y * stride + canvas.x as usize..][..w] {
            rgb.extend_from_slice(&[p.r, p.g, p.b]);
        }
    }
    let (x0, y0) = (question.x as i32 - canvas.x as i32 - BOX_PAD, question.y as i32 - canvas.y as i32 - BOX_PAD);
    let (x1, y1) = (x0 + question.w as i32 + 2 * BOX_PAD, y0 + question.h as i32 + 2 * BOX_PAD);
    for y in y0 - BOX_LINE..y1 + BOX_LINE {
        for x in x0 - BOX_LINE..x1 + BOX_LINE {
            let inside = x >= x0 && x < x1 && y >= y0 && y < y1;
            if inside || x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                continue;
            }
            let i = (y as usize * w + x as usize) * 3;
            rgb[i..i + 3].copy_from_slice(&[BOX.r, BOX.g, BOX.b]);
        }
    }
    (w as u32, h as u32, rgb)
}

fn png(w: u32, h: u32, rgb: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgb).map_err(|e| e.to_string())?;
    writer.finish().map_err(|e| e.to_string())?;
    Ok(out)
}

fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The request, on the network thread: encode the picture, post it, and
/// hand on the reply's text as it comes.
async fn ask(
    client: crate::calls::Client,
    mut body: serde_json::Value,
    (w, h, rgb): (u32, u32, Vec<u8>),
    parts: Parts<String>,
) -> Result<(), Fail> {
    use nib_client::ClientInfo as _;
    body["image"] = base64(&png(w, h, &rgb).map_err(Fail::Server)?).into();
    let mut response = client
        .client()
        .post(format!("{}/ask", client.baseurl()))
        .json(&body)
        .timeout(REPLY_TIMEOUT)
        .send()
        .await
        .map_err(|e| Fail::Unreachable(e.to_string()))?;
    match response.status().as_u16() {
        200..=299 => {}
        401 => return Err(Fail::SignedOut),
        404 => return Err(Fail::NotFound),
        code => {
            let message = response.json::<serde_json::Value>().await.ok().and_then(|v| v["message"].as_str().map(String::from));
            return Err(Fail::Server(message.unwrap_or_else(|| format!("the server answered {code}"))));
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| Fail::Unreachable(e.to_string()))? {
        buf.extend_from_slice(&chunk);
        while let Some(end) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=end).collect();
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(&line) else { continue };
            if let Some(t) = v["text"].as_str() {
                parts.send(t.to_string());
            } else if let Some(e) = v["error"].as_str() {
                return Err(Fail::Server(e.to_string()));
            } else if v["done"] == true {
                return Ok(());
            }
        }
    }
    Err(Fail::Unreachable("the reply was cut off".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn threads_are_random_uuids() {
        let (a, b) = (new_thread(), new_thread());
        assert_ne!(a, b);
        let s = thread_id(&a);
        assert_eq!(s.len(), 36);
        assert_eq!(&s[14..15], "4", "version 4");
    }

    #[test]
    fn the_question_is_boxed_in_red() {
        let panel = vec![Bgrx::WHITE; 100 * 100];
        let canvas = DirtyRect::new(10, 0, 80, 100);
        let (w, h, rgb) = capture(&panel, 100, canvas, DirtyRect::new(40, 40, 10, 10));
        assert_eq!((w, h), (80, 100));
        let at = |x: usize, y: usize| &rgb[(y * 80 + x) * 3..][..3];
        // The box's left edge is BOX_PAD + BOX_LINE left of the question.
        assert_eq!(at(30 - BOX_PAD as usize - 1, 45), [BOX.r, BOX.g, BOX.b]);
        assert_eq!(at(35, 45), [255, 255, 255], "the question itself isn't covered");
        let png = png(w, h, &rgb).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
    }
}
