//! Pen session: UI layer + ink layer composited into the panel.
//!
//! Slint renders into `shadow`; the panel shows `shadow` with ink on top.
//! Live pen segments bypass Slint entirely: they are rasterised straight into
//! the panel in their colour and pushed with [`Refresh::Fast`] ("wet ink"),
//! which shows colour muted. After the pen has been up for [`DRY_DELAY`], the
//! region is refreshed with a quality/colour waveform ("dry ink").
//! `NIB_WET_INK=black` draws wet ink black instead.

use std::time::{Duration, Instant};

use crate::geom::DirtyRect;
use crate::ink::{Ink, Pt, WetStyle};
use crate::pixel::Bgrx;
use crate::refresh::{self, Refresh};

/// Pause after pen-up before drying, so gaps between words don't flash.
pub const DRY_DELAY: Duration = Duration::from_millis(750);
const MIN_RADIUS: f32 = 1.5;
const MAX_RADIUS: f32 = 4.5;
/// Used when the digitiser reports no pressure.
const DEFAULT_PRESSURE: f32 = 0.3;
const ERASER_RADIUS: f32 = 24.0;

pub type Update = (DirtyRect, Refresh);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tool {
    Pen,
    Eraser,
}

pub struct Drawing {
    shadow: Vec<Bgrx>,
    width: u32,
    height: u32,
    canvas: DirtyRect,
    ink: Ink,
    tool: Option<Tool>,
    dry_at: Option<Instant>,
}

fn wet_style_from_env() -> WetStyle {
    match std::env::var("NIB_WET_INK").as_deref() {
        Ok("black") => WetStyle::Black,
        _ => WetStyle::Color,
    }
}

fn radius(pressure: f32) -> f32 {
    let p = if pressure > 0.0 { pressure.min(1.0) } else { DEFAULT_PRESSURE };
    MIN_RADIUS + (MAX_RADIUS - MIN_RADIUS) * p
}

impl Drawing {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            shadow: vec![Bgrx::WHITE; (width * height) as usize],
            width,
            height,
            canvas: DirtyRect::default(),
            ink: Ink::new(wet_style_from_env()),
            tool: None,
            dry_at: None,
        }
    }

    /// Slint's render target (row stride = panel width).
    pub fn shadow_mut(&mut self) -> (&mut [Bgrx], usize) {
        (&mut self.shadow, self.width as usize)
    }

    /// Where ink may go, in panel pixels. Ink is clipped to it.
    pub fn set_canvas(&mut self, canvas: DirtyRect) {
        self.canvas = canvas.intersect(DirtyRect::new(0, 0, self.width, self.height));
    }

    /// Copy UI pixels for `rect` into the panel and draw ink over them.
    pub fn compose(&self, panel: &mut [Bgrx], stride: usize, rect: DirtyRect) {
        let rect = rect.intersect(DirtyRect::new(0, 0, self.width, self.height));
        let (x0, x1) = (rect.x as usize, rect.right() as usize);
        for y in rect.y as usize..rect.bottom() as usize {
            let src = &self.shadow[y * self.width as usize..][x0..x1];
            panel[y * stride..][x0..x1].copy_from_slice(src);
        }
        self.ink.paint(panel, stride, rect.intersect(self.canvas));
    }

    /// Pen touched the glass. Ignored outside the canvas.
    pub fn pen_down(&mut self, p: (f32, f32, f32), eraser: bool, color: Bgrx, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        if !self.canvas.contains(p.0, p.1) {
            return;
        }
        self.dry_at = None;
        if eraser {
            self.tool = Some(Tool::Eraser);
            self.erase(p.0, p.1, panel, stride, out);
        } else {
            self.tool = Some(Tool::Pen);
            let area = self.ink.begin(Pt { x: p.0, y: p.1, r: radius(p.2) }, color);
            self.wet(area, panel, stride, out);
        }
    }

    pub fn pen_move(&mut self, p: (f32, f32, f32), panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        match self.tool {
            Some(Tool::Pen) => {
                let area = self.ink.extend(Pt { x: p.0, y: p.1, r: radius(p.2) });
                self.wet(area, panel, stride, out);
            }
            Some(Tool::Eraser) => self.erase(p.0, p.1, panel, stride, out),
            None => {}
        }
    }

    pub fn pen_up(&mut self, now: Instant) {
        if self.tool.take() == Some(Tool::Pen) {
            self.dry_at = Some(now + DRY_DELAY);
        }
    }

    /// When [`Self::tick`] next has work to do.
    pub fn deadline(&self) -> Option<Instant> {
        self.dry_at
    }

    /// Dry wet ink once its delay has passed.
    pub fn tick(&mut self, now: Instant, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        if self.dry_at.is_some_and(|t| t <= now) {
            self.dry_at = None;
            let area = self.ink.dry();
            self.repaint(area, panel, stride, out);
        }
    }

    pub fn clear(&mut self, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        let area = self.ink.clear();
        self.dry_at = None;
        self.repaint(area, panel, stride, out);
    }

    fn wet(&self, area: DirtyRect, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        let area = area.intersect(self.canvas);
        if !area.is_empty() {
            self.ink.paint(panel, stride, area);
            out.push((area, Refresh::Fast));
        }
    }

    fn erase(&mut self, x: f32, y: f32, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        let area = self.ink.erase_at(x, y, ERASER_RADIUS);
        self.repaint(area, panel, stride, out);
    }

    fn repaint(&self, area: DirtyRect, panel: &mut [Bgrx], stride: usize, out: &mut Vec<Update>) {
        let area = area.intersect(self.canvas);
        if !area.is_empty() {
            self.compose(panel, stride, area);
            out.push((area, refresh::classify(panel, stride, area)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: usize = 100;

    fn setup() -> (Drawing, Vec<Bgrx>) {
        let mut d = Drawing::new(S as u32, S as u32);
        d.set_canvas(DirtyRect::new(10, 10, 80, 80));
        (d, vec![Bgrx::WHITE; S * S])
    }

    #[test]
    fn stroke_is_fast_then_dries_in_colour() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        let red = Bgrx::new(255, 0, 0);
        d.pen_down((20.0, 50.0, 0.5), false, red, &mut px, S, &mut out);
        d.pen_move((60.0, 50.0, 0.5), &mut px, S, &mut out);
        assert!(out.iter().all(|&(_, r)| r == Refresh::Fast));
        assert_eq!(px[50 * S + 40], red, "wet ink is drawn in its colour");

        let t = Instant::now();
        d.pen_up(t);
        out.clear();
        d.tick(t, &mut px, S, &mut out);
        assert!(out.is_empty(), "not dry before the delay");
        d.tick(t + DRY_DELAY, &mut px, S, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].1, Refresh::Color);
        assert_eq!(px[50 * S + 40], red);
    }

    #[test]
    fn pen_outside_canvas_is_ignored() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        d.pen_down((5.0, 5.0, 0.5), false, Bgrx::WHITE, &mut px, S, &mut out);
        d.pen_move((50.0, 50.0, 0.5), &mut px, S, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn clear_restores_ui_pixels() {
        let (mut d, mut px) = setup();
        let mut out = Vec::new();
        d.pen_down((50.0, 50.0, 1.0), false, Bgrx::new(0, 0, 255), &mut px, S, &mut out);
        d.clear(&mut px, S, &mut out);
        assert_eq!(px[50 * S + 50], Bgrx::WHITE);
        assert_eq!(out.last().unwrap().1, Refresh::Mono);
    }
}
