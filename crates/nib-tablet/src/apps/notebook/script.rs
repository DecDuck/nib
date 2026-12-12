//! Handwriting for the Ask brush's replies: text laid out in lines and drawn
//! as pen strokes, so a reply is written on the page like the question was.
//!
//! The letters are Hershey's Script Simplex, a single-stroke cursive
//! (`script.jhf`: ASCII 32-126, one glyph per line, numbered by character).
//! Each glyph line is the number, the point count, then pairs of characters
//! whose code minus `'R'` is a coordinate: first the glyph's left and right
//! edge, then points, with `" R"` lifting the pen. The baseline is y = 9.
//!
//! The Hershey Fonts were originally created by Dr. A. V. Hershey while
//! working at the U. S. National Bureau of Standards. The format of the Font
//! data in this distribution was originally created by James Hurt, Cognition,
//! Inc., 900 Technology Park Drive, Billerica, MA 01821.

use std::sync::OnceLock;

use crate::ink::Pt;

const DATA: &str = include_str!("script.jhf");
const BASELINE: f32 = 9.0;
/// Hershey units from a line's baseline to the next.
const LINE: f32 = 32.0;

struct Glyph {
    left: f32,
    right: f32,
    strokes: Vec<Vec<(f32, f32)>>,
}

fn glyphs() -> &'static [Glyph] {
    static GLYPHS: OnceLock<Vec<Glyph>> = OnceLock::new();
    GLYPHS.get_or_init(|| DATA.lines().filter(|l| l.len() >= 10).map(parse).collect())
}

fn parse(line: &str) -> Glyph {
    let v = |c: u8| c as f32 - b'R' as f32;
    let b = &line.as_bytes()[8..];
    let mut strokes = vec![Vec::new()];
    for pair in b[2..].chunks_exact(2) {
        if pair == b" R" {
            strokes.push(Vec::new());
        } else {
            strokes.last_mut().unwrap().push((v(pair[0]), v(pair[1])));
        }
    }
    strokes.retain(|s| !s.is_empty());
    Glyph { left: v(b[0]), right: v(b[1]), strokes }
}

/// The glyph for `c`: typographic punctuation is written plainly, anything
/// else outside ASCII as `?`.
fn glyph(c: char) -> &'static Glyph {
    let c = match c {
        '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
        '\u{201c}' | '\u{201d}' | '\u{2033}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{2022}' => '-',
        '\t' | '\u{a0}' => ' ',
        c if (' '..='~').contains(&c) => c,
        _ => '?',
    };
    &glyphs()[c as usize - 32]
}

/// Where the next word goes, in page pixels.
#[derive(Debug, Clone, Copy)]
pub struct Pen {
    pub left: f32,
    pub right: f32,
    pub x: f32,
    pub baseline: f32,
    /// Page pixels per Hershey unit.
    pub scale: f32,
    /// Stroke radius.
    pub r: f32,
}

impl Pen {
    /// Line height in page pixels.
    pub fn line(&self) -> f32 {
        LINE * self.scale
    }

    fn width(&self, word: &str) -> f32 {
        word.chars().map(|c| glyph(c).right - glyph(c).left).sum::<f32>() * self.scale
    }

    pub fn new_line(&mut self) {
        self.x = self.left;
        self.baseline += self.line();
    }

    /// Write `word` (no spaces or line breaks in it), on the next line if it
    /// doesn't fit on this one, and broken where it is wider than a line.
    /// Returns its strokes.
    pub fn word(&mut self, word: &str, out: &mut Vec<Vec<Pt>>) {
        if self.x > self.left && self.x + self.width(word) > self.right {
            self.new_line();
        }
        for c in word.chars() {
            let g = glyph(c);
            let w = (g.right - g.left) * self.scale;
            if self.x > self.left && self.x + w > self.right {
                self.new_line();
            }
            for s in &g.strokes {
                let pts = s
                    .iter()
                    .map(|&(x, y)| Pt { x: self.x + (x - g.left) * self.scale, y: self.baseline + (y - BASELINE) * self.scale, r: self.r })
                    .collect();
                out.push(pts);
            }
            self.x += w;
        }
    }

    pub fn space(&mut self) {
        if self.x > self.left {
            self.x += self.width(" ");
        }
    }
}

/// Text as it streams in, written word by word: a word is written once
/// what follows it shows it has ended.
pub struct Writer {
    pub pen: Pen,
    pending: String,
    /// Line breaks seen since the last word.
    breaks: usize,
    spaced: bool,
}

impl Writer {
    pub fn new(pen: Pen) -> Self {
        Writer { pen, pending: String::new(), breaks: 0, spaced: false }
    }

    /// Take more text; returns the strokes of the words it completes.
    pub fn push(&mut self, text: &str) -> Vec<Vec<Pt>> {
        let mut out = Vec::new();
        for c in text.chars() {
            match c {
                '\n' | ' ' | '\t' | '\r' => {
                    self.flush(&mut out);
                    if c == '\n' {
                        self.breaks += 1;
                    } else if c != '\r' {
                        self.spaced = true;
                    }
                }
                c => self.pending.push(c),
            }
        }
        out
    }

    /// The text has ended: the last word's strokes.
    pub fn finish(&mut self) -> Vec<Vec<Pt>> {
        let mut out = Vec::new();
        self.flush(&mut out);
        out
    }

    fn flush(&mut self, out: &mut Vec<Vec<Pt>>) {
        if self.pending.is_empty() {
            return;
        }
        let started = self.pen.x > self.pen.left || self.breaks > 0;
        match self.breaks {
            0 if self.spaced => self.pen.space(),
            0 => {}
            // A paragraph break leaves a blank line.
            n => {
                for _ in 0..n.min(2) {
                    if started {
                        self.pen.new_line();
                    }
                }
            }
        }
        self.breaks = 0;
        self.spaced = false;
        let word = std::mem::take(&mut self.pending);
        self.pen.word(&word, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pen() -> Pen {
        Pen { left: 100.0, right: 600.0, x: 100.0, baseline: 200.0, scale: 2.0, r: 2.0 }
    }

    #[test]
    fn every_printable_character_has_a_glyph() {
        assert_eq!(glyphs().len(), 95);
        assert!(glyph('a').strokes.len() == 1 && !glyph('a').strokes[0].is_empty());
        assert!(glyph(' ').strokes.is_empty() && glyph(' ').right > glyph(' ').left);
        assert!(std::ptr::eq(glyph('\u{2019}'), glyph('\'')));
        assert!(std::ptr::eq(glyph('\u{1f600}'), glyph('?')));
    }

    #[test]
    fn letters_sit_on_the_baseline() {
        let mut out = Vec::new();
        let mut p = pen();
        p.word("an", &mut out);
        let ys = out.iter().flatten().map(|p| p.y);
        let bottom = ys.fold(f32::MIN, f32::max);
        assert!((bottom - 200.0).abs() < 0.01, "x-height letters end on the baseline: {bottom}");
        assert!(p.x > 100.0);
    }

    #[test]
    fn words_wrap_and_paragraphs_leave_a_line() {
        let mut w = Writer::new(pen());
        let mut strokes = w.push("one two three four five six seven eight nine ten");
        strokes.extend(w.finish());
        assert!(w.pen.baseline > 200.0, "wrapped onto more lines");
        assert!(strokes.iter().flatten().all(|p| p.x <= 600.0 + 1.0), "within the right edge");

        let mut w = Writer::new(pen());
        w.push("Hi.\n\nNext");
        assert_eq!(w.pen.baseline, 200.0, "the last word waits for what follows it");
        w.finish();
        assert_eq!(w.pen.baseline, 200.0 + 2.0 * w.pen.line());
    }

    #[test]
    fn words_split_across_chunks_are_written_once() {
        let mut w = Writer::new(pen());
        assert!(w.push("hel").is_empty());
        let a = w.push("lo wor");
        let b = w.finish();
        let mut whole = Writer::new(pen());
        let mut c = whole.push("hello wor");
        c.extend(whole.finish());
        assert_eq!(a.len() + b.len(), c.len());
    }
}
