//! Plain data describing an edited document. Nothing here touches the original file:
//! the opened PDF stays as it was and every change is layered on top, which is what
//! makes undo a simple matter of keeping older copies of the page list.
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::engine::Source;

/// 2-D affine transform `[a b c d e f]`, PDF convention: x' = a·x + c·y + e, y' = b·x + d·y + f.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct M(pub [f64; 6]);

impl M {
    pub const ID: M = M([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    /// Apply `self` first, then `o`.
    pub fn then(self, o: M) -> M {
        let (a, b) = (self.0, o.0);
        M([
            a[0] * b[0] + a[1] * b[2],
            a[0] * b[1] + a[1] * b[3],
            a[2] * b[0] + a[3] * b[2],
            a[2] * b[1] + a[3] * b[3],
            a[4] * b[0] + a[5] * b[2] + b[4],
            a[4] * b[1] + a[5] * b[3] + b[5],
        ])
    }
    pub fn at(self, x: f64, y: f64) -> (f64, f64) {
        let m = self.0;
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }
    pub fn inv(self) -> M {
        let [a, b, c, d, e, f] = self.0;
        let det = a * d - b * c;
        if det.abs() < 1e-12 {
            return M::ID;
        }
        M([
            d / det,
            -b / det,
            -c / det,
            a / det,
            (c * f - d * e) / det,
            (b * e - a * f) / det,
        ])
    }
    /// Bounding box of a transformed rectangle.
    pub fn bbox(self, r: [f64; 4]) -> [f64; 4] {
        let p = [
            self.at(r[0], r[1]),
            self.at(r[2], r[1]),
            self.at(r[2], r[3]),
            self.at(r[0], r[3]),
        ];
        let mut o = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for (x, y) in p {
            o = [o[0].min(x), o[1].min(y), o[2].max(x), o[3].max(y)];
        }
        o
    }
}

/// Maps "view" space (points, origin top-left, y down, page shown at `rot` degrees clockwise)
/// to PDF user space.
pub fn view_to_user(crop: [f64; 4], rot: i32) -> M {
    let [x0, y0, x1, y1] = crop;
    M(match rot.rem_euclid(360) {
        90 => [0.0, 1.0, 1.0, 0.0, x0, y0],
        180 => [-1.0, 0.0, 0.0, 1.0, x1, y0],
        270 => [0.0, -1.0, -1.0, 0.0, x1, y1],
        _ => [1.0, 0.0, 0.0, -1.0, x0, y1],
    })
}

pub fn view_size(crop: [f64; 4], rot: i32) -> (f64, f64) {
    let (w, h) = (crop[2] - crop[0], crop[3] - crop[1]);
    if rot.rem_euclid(180) == 90 { (h, w) } else { (w, h) }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    Sans,
    Serif,
    Mono,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StdFont {
    pub family: Family,
    pub bold: bool,
    pub italic: bool,
}

impl StdFont {
    pub const SANS: StdFont = StdFont { family: Family::Sans, bold: false, italic: false };

    pub fn pdf_name(self) -> &'static str {
        match (self.family, self.bold, self.italic) {
            (Family::Sans, false, false) => "Helvetica",
            (Family::Sans, true, false) => "Helvetica-Bold",
            (Family::Sans, false, true) => "Helvetica-Oblique",
            (Family::Sans, true, true) => "Helvetica-BoldOblique",
            (Family::Serif, false, false) => "Times-Roman",
            (Family::Serif, true, false) => "Times-Bold",
            (Family::Serif, false, true) => "Times-Italic",
            (Family::Serif, true, true) => "Times-BoldItalic",
            (Family::Mono, false, false) => "Courier",
            (Family::Mono, true, false) => "Courier-Bold",
            (Family::Mono, false, true) => "Courier-Oblique",
            (Family::Mono, true, true) => "Courier-BoldOblique",
        }
    }
    pub fn index(self) -> usize {
        self.family as usize * 4 + self.bold as usize + 2 * self.italic as usize
    }
    /// Closest standard font to an arbitrary PDF font name.
    pub fn guess(name: &str) -> StdFont {
        let n = name.to_lowercase();
        let has = |k: &[&str]| k.iter().any(|k| n.contains(k));
        let family = if has(&["courier", "mono", "consol", "code", "typewriter", "cmtt"]) {
            Family::Mono
        } else if has(&["sans", "arial", "helvet"]) {
            Family::Sans
        } else if has(&[
            "times", "serif", "roman", "georgia", "garamond", "cambria", "palatino", "book",
            "minion", "termes", "pagella", "bonum", "schola", "century", "didot", "bodoni", "libertin", "cmr", "cmb", "cmti", "nimbusrom", "caslon", "baskerville",
        ]) {
            Family::Serif
        } else {
            Family::Sans
        };
        StdFont {
            family,
            bold: has(&["bold", "black", "heavy", "semibold", "demi", "cmbx"]),
            italic: has(&["italic", "oblique", "cmti"]),
        }
    }
    /// Distance from the top of a line to its baseline, in ems.
    pub fn ascent(self) -> f64 {
        match self.family {
            Family::Sans => 0.905,
            Family::Serif => 0.891,
            Family::Mono => 0.833,
        }
    }
    pub fn width(self, text: &str) -> f64 {
        let t = &crate::std_widths::STD_WIDTHS[self.index()];
        text.chars().map(|c| t[(winansi(c).unwrap_or(b'?').max(32) - 32) as usize] as f64).sum::<f64>() / 1000.0
    }
}

pub const LINE_HEIGHT: f64 = 1.2;

/// Windows-1252 code for a character, the encoding used for text this program adds.
pub fn winansi(c: char) -> Option<u8> {
    const HI: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
        '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    ];
    match c as u32 {
        9 => Some(32),
        32..=126 | 160..=255 => Some(c as u32 as u8),
        0..=159 => None,
        _ => HI.iter().position(|&h| h == c).map(|i| 128 + i as u8),
    }
}

pub fn from_winansi(b: u8) -> char {
    if (128..160).contains(&b) {
        for c in "€‚ƒ„…†‡ˆ‰Š‹ŒŽ‘’“”•–—˜™š›œžŸ".chars() {
            if winansi(c) == Some(b) {
                return c;
            }
        }
        return '•';
    }
    b as char
}

/// What will actually be written for `s`: anything outside Windows-1252 becomes '?'.
pub fn encodable(s: &str) -> String {
    s.chars().map(|c| if c == '\n' || winansi(c).is_some() { c } else { '?' }).collect()
}

pub struct Picture {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    /// Original JPEG bytes when the file can go into the PDF untouched.
    pub jpeg: Option<Vec<u8>>,
}

#[derive(Clone)]
pub enum Kind {
    Text { text: String, size: f32, font: StdFont },
    /// Straight or freehand strokes, absolute view coordinates.
    Ink { strokes: Vec<Vec<[f32; 2]>>, arrow: bool },
    Highlight,
    Box { filled: bool },
    Cover,
    Redact,
    Image(Arc<Picture>),
}

#[derive(Clone)]
pub struct Obj {
    pub id: u64,
    /// Rotation the page was shown at when this was added; `rect` lives in that view space.
    pub rot: i32,
    pub rect: [f32; 4],
    pub kind: Kind,
    pub color: [u8; 3],
    pub width: f32,
}

impl Obj {
    /// Recompute the box of content-sized objects.
    pub fn refit(&mut self) {
        match &self.kind {
            Kind::Text { text, size, font } => {
                let t = encodable(text);
                let w = t.split('\n').map(|l| font.width(l)).fold(0.0, f64::max) as f32 * size;
                let n = t.split('\n').count() as f32;
                self.rect[2] = self.rect[0] + w.max(size * 0.5);
                self.rect[3] = self.rect[1] + n * size * LINE_HEIGHT as f32;
            }
            Kind::Ink { strokes, .. } => {
                let mut r = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
                for p in strokes.iter().flatten() {
                    r = [r[0].min(p[0]), r[1].min(p[1]), r[2].max(p[0]), r[3].max(p[1])];
                }
                if r[0] <= r[2] {
                    self.rect = r;
                }
            }
            _ => {}
        }
    }
    pub fn translate(&mut self, dx: f32, dy: f32) {
        for (i, d) in [dx, dy, dx, dy].into_iter().enumerate() {
            self.rect[i] += d;
        }
        if let Kind::Ink { strokes, .. } = &mut self.kind {
            for p in strokes.iter_mut().flatten() {
                p[0] += dx;
                p[1] += dy;
            }
        }
    }
    /// Move the bottom-right corner to (x, y).
    pub fn resize(&mut self, x: f32, y: f32) {
        let [x0, y0, x1, y1] = self.rect;
        let (w, h) = ((x1 - x0).max(0.01), (y1 - y0).max(0.01));
        let (mut nx, mut ny) = (x.max(x0 + 4.0), y.max(y0 + 4.0));
        match &mut self.kind {
            Kind::Text { size, .. } => {
                *size = (*size * (ny - y0) / h).clamp(4.0, 300.0);
                self.refit();
                return;
            }
            Kind::Image(p) => {
                let k = ((nx - x0) / p.w as f32).max((ny - y0) / p.h as f32);
                nx = x0 + p.w as f32 * k;
                ny = y0 + p.h as f32 * k;
            }
            Kind::Ink { strokes, arrow } => {
                let line = *arrow || (strokes.len() == 1 && strokes[0].len() == 2);
                let (kx, ky) = if line {
                    (if w < 1.0 { 1.0 } else { (nx - x0) / w }, if h < 1.0 { 1.0 } else { (ny - y0) / h })
                } else {
                    let k = ((nx - x0) / w).max((ny - y0) / h);
                    (k, k)
                };
                for p in strokes.iter_mut().flatten() {
                    p[0] = x0 + (p[0] - x0) * kx;
                    p[1] = y0 + (p[1] - y0) * ky;
                }
                self.refit();
                return;
            }
            _ => {}
        }
        self.rect = [x0, y0, nx, ny];
    }
}

/// Replacement for one line of text that already existed in the page.
#[derive(Clone, Debug, PartialEq)]
pub struct TextEdit {
    pub text: String,
    /// Relative to the original size.
    pub scale: f64,
    /// `None` keeps the original colors.
    pub color: Option<[u8; 3]>,
    /// How far the line was moved, in user space.
    pub offset: [f64; 2],
}

#[derive(Clone)]
pub struct PageState {
    pub uid: u64,
    pub src: Arc<Source>,
    pub idx: usize,
    /// Extra rotation the user applied.
    pub rot: i32,
    pub objs: Vec<Obj>,
    /// Keyed by index of the text line within the page.
    pub edits: BTreeMap<usize, TextEdit>,
    pub fields: BTreeMap<lopdf::ObjectId, String>,
    /// Bumped whenever `edits` or `fields` change, so the page picture is redrawn.
    pub rev: u64,
}

impl PageState {
    pub fn total_rot(&self) -> i32 {
        (self.src.pages[self.idx].rot + self.rot).rem_euclid(360)
    }
    pub fn crop(&self) -> [f64; 4] {
        self.src.pages[self.idx].crop
    }
    pub fn size(&self) -> (f64, f64) {
        view_size(self.crop(), self.total_rot())
    }
    pub fn to_user(&self) -> M {
        view_to_user(self.crop(), self.total_rot())
    }
    pub fn pristine(&self) -> bool {
        self.edits.is_empty() && self.fields.is_empty()
    }
}
