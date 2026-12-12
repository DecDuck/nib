//! Handwriting for the Ask brush's replies: text laid out in lines and drawn
//! as pen strokes, so a reply is written on the page like the question was.
//!
//! The letters are single-line fonts, a [`Hand`] picked in Settings > Pen &
//! ink: EMS Pepita, a handwriting font, and four Hershey fonts (licences and
//! acknowledgements: `hand-LICENSE.txt`). Each is converted to a
//! `hand-*.txt`: ASCII 32-126, one glyph per line, `<code> <advance>` then
//! its strokes separated by `;`, each `x,y` points. Units: capitals are 21
//! high, y down from the baseline, x from where the glyph starts.

use std::sync::OnceLock;

use crate::ink::Pt;

/// Units from a line's baseline to the next.
const LINE: f32 = 32.0;

/// The handwriting replies are written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Hand {
    #[default]
    Pepita,
    RomanDuplex,
    RomanSimplex,
    ScriptSimplex,
    ItalicComplex,
}

impl Hand {
    /// In the order Settings lists them.
    pub const ALL: [Hand; 5] = [Hand::Pepita, Hand::RomanDuplex, Hand::RomanSimplex, Hand::ScriptSimplex, Hand::ItalicComplex];

    /// Its name in the settings file.
    pub fn id(self) -> &'static str {
        match self {
            Hand::Pepita => "pepita",
            Hand::RomanDuplex => "roman-duplex",
            Hand::RomanSimplex => "roman-simplex",
            Hand::ScriptSimplex => "script-simplex",
            Hand::ItalicComplex => "italic-complex",
        }
    }

    /// The hand named `id`, or the default.
    pub fn from_id(id: &str) -> Hand {
        Hand::ALL.into_iter().find(|h| h.id() == id).unwrap_or_default()
    }

    /// Its name in Settings.
    pub fn name(self) -> &'static str {
        match self {
            Hand::Pepita => "Handwriting (EMS Pepita)",
            Hand::RomanDuplex => "Roman Duplex",
            Hand::RomanSimplex => "Roman Simplex",
            Hand::ScriptSimplex => "Script",
            Hand::ItalicComplex => "Italic",
        }
    }

    fn data(self) -> &'static str {
        match self {
            Hand::Pepita => include_str!("hand-pepita.txt"),
            Hand::RomanDuplex => include_str!("hand-roman-duplex.txt"),
            Hand::RomanSimplex => include_str!("hand-roman-simplex.txt"),
            Hand::ScriptSimplex => include_str!("hand-script-simplex.txt"),
            Hand::ItalicComplex => include_str!("hand-italic-complex.txt"),
        }
    }

    fn index(self) -> usize {
        Hand::ALL.iter().position(|&h| h == self).unwrap_or(0)
    }
}

struct Glyph {
    advance: f32,
    strokes: Vec<Vec<(f32, f32)>>,
}

fn glyphs(hand: Hand) -> &'static [Glyph] {
    static GLYPHS: [OnceLock<Vec<Glyph>>; Hand::ALL.len()] = [const { OnceLock::new() }; Hand::ALL.len()];
    GLYPHS[hand.index()].get_or_init(|| hand.data().lines().filter(|l| !l.is_empty()).map(parse).collect())
}

fn parse(line: &str) -> Glyph {
    let mut parts = line.splitn(3, ' ');
    let (_code, advance, body) = (parts.next(), parts.next().unwrap_or("0"), parts.next().unwrap_or(""));
    let point = |p: &str| {
        let (x, y) = p.split_once(',').unwrap_or(("0", "0"));
        (x.parse().unwrap_or(0.0), y.parse().unwrap_or(0.0))
    };
    let strokes = body.split(';').filter(|s| !s.is_empty()).map(|s| s.split(' ').map(point).collect()).collect();
    Glyph { advance: advance.parse().unwrap_or(0.0), strokes }
}

/// The glyph for `c`: typographic punctuation is written plainly, anything
/// else outside ASCII as `?`.
fn glyph(hand: Hand, c: char) -> &'static Glyph {
    let c = match c {
        '\u{2018}' | '\u{2019}' | '\u{2032}' => '\'',
        '\u{201c}' | '\u{201d}' | '\u{2033}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{2022}' => '-',
        '\t' | '\u{a0}' => ' ',
        c if (' '..='~').contains(&c) => c,
        _ => '?',
    };
    &glyphs(hand)[c as usize - 32]
}

/// Where the next word goes, in page pixels.
#[derive(Debug, Clone, Copy)]
pub struct Pen {
    pub left: f32,
    pub right: f32,
    pub x: f32,
    pub baseline: f32,
    /// Page pixels per script unit.
    pub scale: f32,
    /// Stroke radius.
    pub r: f32,
    pub hand: Hand,
}

impl Pen {
    /// Line height in page pixels.
    pub fn line(&self) -> f32 {
        LINE * self.scale
    }

    fn width(&self, word: &str) -> f32 {
        word.chars().map(|c| glyph(self.hand, c).advance).sum::<f32>() * self.scale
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
            let g = glyph(self.hand, c);
            let w = g.advance * self.scale;
            if self.x > self.left && self.x + w > self.right {
                self.new_line();
            }
            for s in &g.strokes {
                let pts = s
                    .iter()
                    .map(|&(x, y)| Pt { x: self.x + x * self.scale, y: self.baseline + y * self.scale, r: self.r })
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
        Pen { left: 100.0, right: 600.0, x: 100.0, baseline: 200.0, scale: 2.0, r: 2.0, hand: Hand::Pepita }
    }

    #[test]
    fn every_printable_character_has_a_glyph() {
        for hand in Hand::ALL {
            assert_eq!(glyphs(hand).len(), 95, "{hand:?}");
            assert_eq!(Hand::from_id(hand.id()), hand);
            for c in ' '..='~' {
                let g = glyph(hand, c);
                assert!(g.advance > 0.0 && (c == ' ' || !g.strokes.is_empty()), "{hand:?} {c:?}");
            }
            assert!(glyph(hand, ' ').strokes.is_empty());
        }
        let p = Hand::Pepita;
        assert!(glyph(p, 'a').strokes.len() == 1 && !glyph(p, 'a').strokes[0].is_empty());
        assert!(std::ptr::eq(glyph(p, '\u{2019}'), glyph(p, '\'')));
        assert!(std::ptr::eq(glyph(p, '\u{1f600}'), glyph(p, '?')));
        assert_eq!(Hand::from_id("nonsense"), Hand::Pepita);
    }

    #[test]
    fn letters_sit_on_the_baseline() {
        for hand in Hand::ALL {
            let mut out = Vec::new();
            let mut p = Pen { hand, ..pen() };
            p.word("an", &mut out);
            let ys = out.iter().flatten().map(|p| p.y);
            let bottom = ys.fold(f32::MIN, f32::max);
            assert!((bottom - 200.0).abs() < 2.5, "{hand:?}: x-height letters end on the baseline: {bottom}");
            assert!(p.x > 100.0);
        }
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
