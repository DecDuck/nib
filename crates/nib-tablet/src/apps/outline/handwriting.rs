//! Writing into the Outline app's field with the pen. The strokes are drawn
//! straight into the panel with the fast waveform (AGENTS.md rule 9: ink
//! never waits for the UI) and, [`PAUSE`] after the pen lifts, sent to the
//! nib server to read (`POST /handwriting`: MyScript, or a model; see
//! nib-server's `handwriting.rs`). The text it reads is added to the field,
//! and the strokes it read are cleared with one quality refresh of the UI
//! under them. Strokes written while a reading is out wait for it, then go
//! together.
//!
//! The ink layer (`drawing.rs`) has no canvas on this page, so the field's
//! pixels are this module's while it writes: Slint redraws them only when
//! the field changes, which is when the reading arrives.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use slint::Global as _;

use crate::app::AppWindow;
use crate::apps::AppCx;
use crate::calls::{CallId, Client, Cloud, Fail};
use crate::display::InputEvent;
use crate::geom::DirtyRect;
use crate::pixel::Bgrx;
use crate::platform::SCALE_FACTOR;
use crate::refresh::Refresh;

/// How long the pen rests before what it wrote is read.
pub const PAUSE: Duration = Duration::from_millis(900);
/// The Paper Pro's pixels to the inch.
const DPI: f32 = 229.0;
/// Stroke radius, panel pixels.
const R: f32 = 2.2;
const INK: Bgrx = Bgrx::new(0, 0, 0);

/// A stroke: its points (panel pixels) and when each was made (ms since 1970).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stroke {
    pub pts: Vec<(f32, f32)>,
    pub t: Vec<i64>,
}

#[derive(Default)]
pub struct Writing {
    /// Strokes not sent yet, and the one the pen is writing (last).
    strokes: Vec<Stroke>,
    /// The pen is down in the field.
    down: bool,
    /// Where the strokes not yet read are drawn.
    area: DirtyRect,
    send_at: Option<Instant>,
    /// The reading out, and where the strokes it reads are drawn.
    call: Option<(CallId, DirtyRect)>,
    result: Rc<RefCell<Option<Result<String, Fail>>>>,
    /// Wakes the loop when the pause is over.
    timer: slint::Timer,
}

/// The field's area for the pen, panel pixels (empty while it doesn't show).
fn field(ui: &AppWindow) -> DirtyRect {
    let s = SCALE_FACTOR;
    let (x, y, w, h) = (ui.get_outline_write_x(), ui.get_outline_write_y(), ui.get_outline_write_width(), ui.get_outline_write_height());
    // Inside the field's outline, so ink never touches it.
    DirtyRect::from_bounds((x + 4.0) * s, (y + 4.0) * s, (x + w - 4.0) * s, (y + h - 4.0) * s)
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Draw a dot of ink at (`x`, `y`), clipped to `clip`: the rect it touched.
fn dot(panel: &mut [Bgrx], stride: usize, clip: DirtyRect, x: f32, y: f32) -> DirtyRect {
    let area = DirtyRect::from_bounds(x - R, y - R, x + R + 1.0, y + R + 1.0).intersect(clip);
    for py in area.y..area.bottom() {
        for px in area.x..area.right() {
            let (dx, dy) = (px as f32 + 0.5 - x, py as f32 + 0.5 - y);
            if dx * dx + dy * dy <= R * R {
                panel[py as usize * stride + px as usize] = INK;
            }
        }
    }
    area
}

/// Draw the segment from `a` to `b`: the rect it touched.
fn segment(panel: &mut [Bgrx], stride: usize, clip: DirtyRect, a: (f32, f32), b: (f32, f32)) -> DirtyRect {
    let steps = (b.0 - a.0).hypot(b.1 - a.1).ceil().max(1.0) as usize;
    (1..=steps).fold(DirtyRect::default(), |area, i| {
        let t = i as f32 / steps as f32;
        area.union(dot(panel, stride, clip, a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t))
    })
}

/// Draw a whole stroke.
fn draw(panel: &mut [Bgrx], stride: usize, clip: DirtyRect, s: &Stroke) -> DirtyRect {
    let Some(&first) = s.pts.first() else { return DirtyRect::default() };
    let start = dot(panel, stride, clip, first.0, first.1);
    s.pts.windows(2).fold(start, |area, w| area.union(segment(panel, stride, clip, w[0], w[1])))
}

impl Writing {
    /// Pen input. True if it was writing in the field.
    pub fn pen(&mut self, cx: &mut AppCx, event: InputEvent) -> bool {
        let clip = field(cx.ui());
        match event {
            InputEvent::PenDown { x, y, eraser: false, .. } if clip.contains(x, y) => {
                self.down = true;
                crate::app::OutlineUi::get(cx.ui()).set_inking(true);
                self.send_at = None;
                self.strokes.push(Stroke { pts: vec![(x, y)], t: vec![now_ms()] });
                let area = dot(cx.panel, cx.stride, clip, x, y);
                self.area = self.area.union(area);
                cx.updates.push((area, Refresh::Fast));
            }
            InputEvent::PenMove { x, y, .. } if self.down => {
                let Some(s) = self.strokes.last_mut() else { return false };
                let last = *s.pts.last().unwrap_or(&(x, y));
                if (x - last.0).hypot(y - last.1) < 1.0 {
                    return true;
                }
                s.pts.push((x, y));
                s.t.push(now_ms());
                let area = segment(cx.panel, cx.stride, clip, last, (x, y));
                self.area = self.area.union(area);
                cx.updates.push((area, Refresh::Fast));
            }
            InputEvent::PenUp if self.down => {
                self.down = false;
                self.send_at = Some(Instant::now() + PAUSE);
                // Only to wake the loop: `frame` sends.
                self.timer.start(slint::TimerMode::SingleShot, PAUSE, || {});
            }
            _ => return false,
        }
        true
    }

    /// Once per loop turn: send what is due, and take a reading that came.
    /// Returns the text read, or why it couldn't be, once.
    pub fn frame(&mut self, cx: &mut AppCx) -> Option<Result<String, Fail>> {
        let mut out = None;
        if let Some(result) = self.result.borrow_mut().take() {
            let read = self.call.take().map(|(_, area)| area).unwrap_or_default();
            // The UI as it is under the strokes read, and the ones still
            // waiting drawn over it again.
            cx.ink.compose(cx.panel, cx.stride, read);
            let clip = field(cx.ui());
            for s in &self.strokes {
                draw(cx.panel, cx.stride, clip.intersect(read), s);
            }
            cx.updates.push((read, Refresh::Mono));
            out = Some(result);
            if self.strokes.is_empty() {
                crate::app::OutlineUi::get(cx.ui()).set_inking(false);
            }
        }
        let due = self.send_at.is_some_and(|t| Instant::now() >= t);
        if due && !self.down && self.call.is_none() && !self.strokes.is_empty() {
            self.send_at = None;
            let strokes = std::mem::take(&mut self.strokes);
            let area = std::mem::take(&mut self.area);
            let id = send(cx.cloud(), strokes, self.result.clone());
            self.call = Some((id, area));
        }
        out
    }

    /// Writing that hasn't been read yet: the pen down in the field, strokes
    /// waiting, or a reading out.
    pub fn busy(&self) -> bool {
        self.down || !self.strokes.is_empty() || self.call.is_some()
    }

    /// Read what is waiting now, without the pause.
    pub fn hurry(&mut self) {
        if !self.strokes.is_empty() {
            self.send_at = Some(Instant::now());
        }
    }

    /// Forget the strokes (the app opened afresh). Strokes left unread when
    /// the page is left are read when it shows again.
    pub fn reset(&mut self, cloud: &Cloud) {
        if let Some((id, _)) = self.call.take() {
            cloud.cancel(id);
        }
        self.strokes.clear();
        self.area = DirtyRect::default();
        self.send_at = None;
        self.down = false;
        self.result.borrow_mut().take();
    }
}

/// The request's body: strokes as the server takes them.
pub fn body(strokes: &[Stroke]) -> serde_json::Value {
    let strokes: Vec<serde_json::Value> = strokes
        .iter()
        .map(|s| {
            serde_json::json!({
                "x": s.pts.iter().map(|p| p.0).collect::<Vec<_>>(),
                "y": s.pts.iter().map(|p| p.1).collect::<Vec<_>>(),
                "t": s.t,
            })
        })
        .collect();
    serde_json::json!({ "strokes": strokes, "dpi": DPI })
}

fn send(cloud: &Cloud, strokes: Vec<Stroke>, result: Rc<RefCell<Option<Result<String, Fail>>>>) -> CallId {
    let body = body(&strokes);
    cloud.call(
        move |c: Client| async move {
            let body: nib_client::types::HandwritingRequest =
                serde_json::from_value(body).map_err(|e| Fail::Server(e.to_string()))?;
            super::reply(c.read_handwriting().body(body).send().await).await.map(|r| r.text)
        },
        move |r| *result.borrow_mut() = Some(r),
    )
}

/// `field` with `text` added, a space between.
pub fn append(field: &str, text: &str) -> String {
    let text = text.trim();
    match (field.trim_end(), text) {
        (f, "") => f.to_string(),
        ("", t) => t.to_string(),
        (f, t) => format!("{f} {t}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_are_added_with_a_space() {
        assert_eq!(append("", " vex "), "vex");
        assert_eq!(append("where is", "Vex"), "where is Vex");
        assert_eq!(append("vex ", ""), "vex");
    }

    #[test]
    fn strokes_are_drawn_inside_the_field() {
        let (w, h) = (100usize, 50usize);
        let mut px = vec![Bgrx::WHITE; w * h];
        let clip = DirtyRect::new(10, 10, 60, 30);
        let s = Stroke { pts: vec![(5.0, 20.0), (90.0, 20.0)], t: vec![0, 1] };
        let area = draw(&mut px, w, clip, &s);
        assert_eq!((area.x, area.right()), (10, 70), "clipped to the field");
        assert_eq!(px[20 * w + 40], INK);
        assert_eq!(px[20 * w + 80], Bgrx::WHITE);
        let b = body(&[s]);
        assert_eq!(b["strokes"][0]["x"][1], 90.0);
        assert_eq!(b["dpi"], DPI as f64);
    }
}
