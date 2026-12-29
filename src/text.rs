//! Finds the text on a page: which characters, where they sit, and which content-stream
//! operator painted them. Search, selection and editing of existing text all rest on this.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::model::{Family, M, StdFont, from_winansi};

pub struct Font {
    pub name: String,
    /// Closest standard font.
    pub std: StdFont,
    pub wide: bool,
    pub embedded: bool,
    pub subset: bool,
    map: HashMap<u32, String>,
    widths: HashMap<u32, f64>,
    dw: f64,
    /// Glyph-space unit; 1/1000 except for Type 3 fonts.
    unit: f64,
    type3: bool,
}

#[derive(Clone)]
pub struct Ch {
    pub s: String,
    /// Character code in the run's font; `None` for a space that is only a gap.
    pub code: Option<u32>,
    /// Extent along the baseline, in ems of the run.
    pub x0: f64,
    pub x1: f64,
}

pub struct Run {
    /// Operator index in the page's own content, `None` inside embedded graphics.
    pub op: Option<usize>,
    /// Unit em square at the baseline start → user space.
    pub m: M,
    pub chars: Vec<Ch>,
    pub width: f64,
    pub font_key: Vec<u8>,
    pub font: Arc<Font>,
    pub color: [f32; 3],
    pub hidden: bool,
}

/// A stretch of a line in one font.
#[derive(Clone)]
pub struct Piece {
    pub font_key: Vec<u8>,
    pub font: Arc<Font>,
    /// Unit em square at the piece's start → user space.
    pub m: M,
    /// Same start, in ems of the line, and the piece's em relative to the line's.
    pub x: f64,
    pub k: f64,
    pub color: [f32; 3],
}

/// One painted glyph; stands for one or more characters (ligatures).
#[derive(Clone)]
pub struct Glyph {
    pub piece: usize,
    pub code: Option<u32>,
    /// Index of its first character in the line's text.
    pub at: usize,
    pub len: usize,
    /// Extent in ems of the line.
    pub x0: f64,
    pub x1: f64,
}

#[derive(Clone)]
pub struct Line {
    pub text: String,
    /// One entry per char of `text`: extent along the baseline in ems of `m`.
    pub xs: Vec<(f32, f32)>,
    pub m: M,
    pub width: f64,
    pub ops: Vec<usize>,
    pub editable: bool,
    pub hidden: bool,
    pub pieces: Vec<Piece>,
    pub glyphs: Vec<Glyph>,
    /// The piece covering most of the line.
    pub main: usize,
}

impl Line {
    fn add(&mut self, r: Run, x: f64, k: f64) {
        let piece = self.pieces.len();
        for c in &r.chars {
            let len = c.s.chars().count();
            let (x0, x1) = (x + c.x0 * k, x + c.x1 * k);
            self.glyphs.push(Glyph { piece, code: c.code, at: self.xs.len(), len, x0, x1 });
            for (i, ch) in c.s.chars().enumerate() {
                let at = |i: usize| (x0 + (x1 - x0) * i as f64 / len as f64) as f32;
                self.text.push(ch);
                self.xs.push((at(i), at(i + 1)));
            }
        }
        self.width = self.width.max(x + r.width * k);
        self.ops.extend(r.op);
        self.pieces.push(Piece { font_key: r.font_key, font: r.font, m: r.m, x, k, color: r.color });
    }
    /// Rough width of some replacement text, in ems of the line.
    pub fn font_width(&self, text: &str) -> f64 {
        self.font().std.width(text)
    }
    pub fn font(&self) -> &Font {
        &self.pieces[self.main].font
    }
    pub fn color(&self) -> [u8; 3] {
        self.pieces[self.main].color.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
    }
    /// Box of characters `a..b` in ems of `m`.
    pub fn em_rect(&self, a: usize, b: usize) -> [f64; 4] {
        let x0 = self.xs.get(a).map_or(0.0, |x| x.0);
        let x1 = b.checked_sub(1).and_then(|b| self.xs.get(b)).map_or(self.width as f32, |x| x.1);
        [x0 as f64, -0.22, x1 as f64, 0.86]
    }
}

#[derive(Clone)]
pub struct PageText {
    /// Where pictures are, in user space.
    pub images: Vec<[f64; 4]>,
    pub lines: Vec<Line>,
    /// Codes seen on the page, per font: what a subset font can certainly draw.
    pub used: HashMap<Vec<u8>, HashSet<u32>>,
}

/// Largest decoded content or font table that will be processed; stops "zip bombs".
pub const MAX_STREAM: usize = 256 << 20;
/// Operators processed per page, embedded graphics included. Graphics can refer to each
/// other, so a tiny crafted file could otherwise ask for billions.
const MAX_OPS: usize = 5_000_000;
/// Entries in one font table; real fonts have at most 65,536.
const MAX_CODES: usize = 200_000;

pub fn num(o: &Object) -> f64 {
    match o {
        Object::Integer(i) => *i as f64,
        Object::Real(r) => *r as f64,
        _ => 0.0,
    }
}

pub fn deref<'a>(doc: &'a Document, o: &'a Object) -> &'a Object {
    doc.dereference(o).map(|x| x.1).unwrap_or(o)
}

pub fn get<'a>(doc: &'a Document, d: &'a Dictionary, k: &[u8]) -> Option<&'a Object> {
    d.get(k).ok().map(|o| deref(doc, o)).filter(|o| !o.is_null())
}

pub fn get_dict<'a>(doc: &'a Document, d: &'a Dictionary, k: &[u8]) -> Option<&'a Dictionary> {
    match get(doc, d, k)? {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

fn glyph_names() -> &'static HashMap<&'static str, char> {
    static T: OnceLock<HashMap<&'static str, char>> = OnceLock::new();
    T.get_or_init(|| {
        include_str!("../assets/glyphs.txt")
            .lines()
            .filter_map(|l| {
                let (n, u) = l.split_once(' ')?;
                Some((n, char::from_u32(u32::from_str_radix(u.trim(), 16).ok()?)?))
            })
            .collect()
    })
}

fn glyph_to_text(name: &str) -> Option<String> {
    let base = name.split('.').next().unwrap_or(name);
    if let Some(c) = glyph_names().get(base) {
        return Some(match c {
            'ﬀ' => "ff".into(),
            'ﬁ' => "fi".into(),
            'ﬂ' => "fl".into(),
            'ﬃ' => "ffi".into(),
            'ﬄ' => "ffl".into(),
            c => c.to_string(),
        });
    }
    if base.contains('_') {
        return base.split('_').map(glyph_to_text).collect();
    }
    let hex = base.strip_prefix("uni").or_else(|| base.strip_prefix('u'))?;
    let hex = hex.get(..hex.len().min(if base.starts_with("uni") { 4 } else { 6 }))?;
    char::from_u32(u32::from_str_radix(hex, 16).ok()?).map(|c| c.to_string())
}

fn base_encoding(name: &[u8]) -> HashMap<u32, String> {
    match name {
        b"WinAnsiEncoding" => {
            (32u32..256).filter(|c| *c != 127).map(|c| (c, from_winansi(c as u8).to_string())).collect()
        }
        b"MacRomanEncoding" => {
            let hi: Vec<char> = include_str!("../assets/macroman.txt").chars().collect();
            (32u32..256)
                .filter_map(|c| {
                    let ch = if c < 127 { char::from_u32(c)? } else { *hi.get((c as usize).checked_sub(128)?)? };
                    Some((c, ch.to_string()))
                })
                .collect()
        }
        _ => include_str!("../assets/stdenc.txt")
            .lines()
            .filter_map(|l| {
                let (c, n) = l.split_once(' ')?;
                Some((c.parse().ok()?, glyph_to_text(n.trim())?))
            })
            .collect(),
    }
}

fn utf16be(b: &[u8]) -> String {
    let u: Vec<u16> = b.chunks(2).map(|c| if c.len() == 2 { (c[0] as u16) << 8 | c[1] as u16 } else { c[0] as u16 }).collect();
    String::from_utf16_lossy(&u).replace('\0', "")
}

fn parse_tounicode(data: &[u8]) -> HashMap<u32, String> {
    #[derive(Debug)]
    enum T {
        Hex(Vec<u8>),
        Open,
        Close,
        Word(Vec<u8>),
    }
    let mut toks = Vec::new();
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'%' => {
                while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                    i += 1;
                }
            }
            b'<' if data.get(i + 1) == Some(&b'<') => i += 2,
            b'>' => i += 1,
            b'<' => {
                let mut nib = Vec::new();
                i += 1;
                while i < data.len() && data[i] != b'>' {
                    if let Some(d) = (data[i] as char).to_digit(16) {
                        nib.push(d as u8);
                    }
                    i += 1;
                }
                i += 1;
                if nib.len() % 2 == 1 {
                    nib.push(0);
                }
                toks.push(T::Hex(nib.chunks(2).map(|c| c[0] << 4 | c[1]).collect()));
            }
            b'[' => {
                toks.push(T::Open);
                i += 1;
            }
            b']' => {
                toks.push(T::Close);
                i += 1;
            }
            c if c.is_ascii_whitespace() => i += 1,
            _ => {
                let s = i;
                i += 1;
                while i < data.len() && !data[i].is_ascii_whitespace() && !b"<>[]%".contains(&data[i]) {
                    i += 1;
                }
                toks.push(T::Word(data[s..i].to_vec()));
            }
        }
    }
    let code = |b: &[u8]| b.iter().take(4).fold(0u32, |a, x| a << 8 | *x as u32);
    let mut out = HashMap::new();
    let mut left = MAX_CODES;
    let mut i = 0;
    while i < toks.len() && left > 0 {
        let T::Word(w) = &toks[i] else {
            i += 1;
            continue;
        };
        i += 1;
        if w == b"beginbfchar" {
            while let (Some(T::Hex(a)), Some(T::Hex(b))) = (toks.get(i), toks.get(i + 1)) {
                out.insert(code(a), utf16be(b));
                i += 2;
            }
        } else if w == b"beginbfrange" {
            while let (Some(T::Hex(a)), Some(T::Hex(b))) = (toks.get(i), toks.get(i + 1)) {
                let (lo, hi) = (code(a), code(b));
                let hi = hi.min(lo.saturating_add(0xffff.min(left as u32)));
                i += 2;
                match toks.get(i) {
                    Some(T::Hex(d)) => {
                        left = left.saturating_sub(hi.saturating_sub(lo) as usize + 1);
                        for (k, c) in (lo..=hi).enumerate() {
                            let mut d = d.clone();
                            // Only the last UTF-16 unit counts up.
                            let n = d.len();
                            if n >= 2 {
                                let v = ((d[n - 2] as u32) << 8 | d[n - 1] as u32).wrapping_add(k as u32);
                                d[n - 2] = (v >> 8) as u8;
                                d[n - 1] = v as u8;
                            } else if n == 1 {
                                d[0] = d[0].wrapping_add(k as u8);
                            }
                            out.insert(c, utf16be(&d));
                        }
                        i += 1;
                    }
                    Some(T::Open) => {
                        i += 1;
                        let mut c = lo;
                        while let Some(T::Hex(d)) = toks.get(i) {
                            out.insert(c, utf16be(d));
                            c = c.wrapping_add(1);
                            i += 1;
                        }
                        i += 1;
                    }
                    _ => break,
                }
            }
        }
    }
    out
}

impl Font {
    fn load(doc: &Document, d: &Dictionary) -> Font {
        let sub = get(doc, d, b"Subtype").and_then(|o| o.as_name().ok()).unwrap_or(b"");
        let raw = get(doc, d, b"BaseFont").and_then(|o| o.as_name().ok()).unwrap_or(b"");
        let raw = String::from_utf8_lossy(raw).to_string();
        let subset = raw.len() > 7 && raw.as_bytes()[6] == b'+';
        let name = if subset { raw[7..].to_string() } else { raw };
        let wide = sub == b"Type0";
        let type3 = sub == b"Type3";
        let mut f = Font {
            wide,
            embedded: type3,
            subset,
            map: HashMap::new(),
            widths: HashMap::new(),
            dw: 1000.0,
            unit: 0.001,
            type3,
            std: StdFont::guess(&name),
            name,
        };
        let desc_owner = if wide {
            get(doc, d, b"DescendantFonts")
                .and_then(|o| o.as_array().ok())
                .and_then(|a| a.first())
                .and_then(|o| deref(doc, o).as_dict().ok())
        } else {
            Some(d)
        };
        let desc = desc_owner.and_then(|d| get_dict(doc, d, b"FontDescriptor"));
        if let Some(desc) = desc {
            // When the name says nothing, the file's own description of the font might.
            let flags = get(doc, desc, b"Flags").map_or(0.0, num) as i64;
            let n = f.name.to_lowercase();
            if f.std.family == Family::Sans && !["sans", "arial", "helvet"].iter().any(|k| n.contains(k)) {
                if flags & 1 != 0 {
                    f.std.family = Family::Mono;
                } else if flags & 2 != 0 {
                    f.std.family = Family::Serif;
                }
            }
            f.std.bold |= flags & (1 << 18) != 0;
            f.std.italic |= flags & (1 << 6) != 0;
            f.embedded |= [&b"FontFile"[..], b"FontFile2", b"FontFile3"].iter().any(|k| desc.has(k));
        }
        if wide {
            if let Some(cid) = desc_owner {
                f.dw = get(doc, cid, b"DW").map_or(1000.0, num);
                if let Some(Ok(w)) = get(doc, cid, b"W").map(|o| o.as_array()) {
                    let mut i = 0;
                    let mut left = MAX_CODES;
                    while i + 1 < w.len() && left > 0 {
                        let first = (num(deref(doc, &w[i])) as u32).min(0xffff);
                        if let Object::Array(a) = deref(doc, &w[i + 1]) {
                            for (k, v) in a.iter().enumerate() {
                                f.widths.insert(first + k as u32, num(deref(doc, v)));
                            }
                            i += 2;
                        } else if i + 2 < w.len() {
                            let last = (num(deref(doc, &w[i + 1])) as u32).min(0xffff);
                            left = left.saturating_sub((last.saturating_sub(first)) as usize + 1);
                            let v = num(deref(doc, &w[i + 2]));
                            for c in first..=last {
                                f.widths.insert(c, v);
                            }
                            i += 3;
                        } else {
                            break;
                        }
                    }
                }
            }
        } else {
            let first = (get(doc, d, b"FirstChar").map_or(0.0, num) as u32).min(255);
            if let Some(Ok(w)) = get(doc, d, b"Widths").map(|o| o.as_array()) {
                for (k, v) in w.iter().enumerate() {
                    f.widths.insert(first + k as u32, num(deref(doc, v)));
                }
                f.dw = desc.and_then(|d| get(doc, d, b"MissingWidth")).map_or(0.0, num);
            } else {
                let t = &crate::std_widths::STD_WIDTHS[f.std.index()];
                for (k, w) in t.iter().enumerate() {
                    f.widths.insert(32 + k as u32, *w as f64);
                }
                f.dw = 500.0;
            }
            if type3 {
                f.unit = get(doc, d, b"FontMatrix")
                    .and_then(|o| o.as_array().ok())
                    .and_then(|a| a.first())
                    .map_or(0.001, |o| num(deref(doc, o)));
            }
            let enc = get(doc, d, b"Encoding");
            let symbolic = desc.and_then(|d| get(doc, d, b"Flags")).map_or(0.0, num) as i64 & 4 != 0;
            f.map = match enc {
                Some(Object::Name(n)) => base_encoding(n),
                Some(Object::Dictionary(e)) => {
                    let mut m = match get(doc, e, b"BaseEncoding") {
                        Some(Object::Name(n)) => base_encoding(n),
                        _ if symbolic && f.embedded => HashMap::new(),
                        _ => base_encoding(b"StandardEncoding"),
                    };
                    if let Some(Object::Array(a)) = get(doc, e, b"Differences") {
                        let mut c = 0u32;
                        for o in a {
                            match deref(doc, o) {
                                Object::Name(n) => {
                                    match glyph_to_text(&String::from_utf8_lossy(n)) {
                                        Some(t) => m.insert(c, t),
                                        None => m.remove(&c),
                                    };
                                    c = c.wrapping_add(1);
                                }
                                o => c = num(o) as u32,
                            }
                        }
                    }
                    m
                }
                _ => base_encoding(if f.embedded && symbolic { b"WinAnsiEncoding" } else { b"StandardEncoding" }),
            };
        }
        if let Some(Object::Stream(s)) = get(doc, d, b"ToUnicode") {
            if let Ok(data) = s.get_plain_content_with_limit(MAX_STREAM) {
                let m = parse_tounicode(&data);
                if !m.is_empty() {
                    f.map.extend(m);
                }
            }
        }
        f
    }

    fn codes(&self, b: &[u8]) -> Vec<u32> {
        if self.wide {
            b.chunks(2).map(|c| if c.len() == 2 { (c[0] as u32) << 8 | c[1] as u32 } else { c[0] as u32 }).collect()
        } else {
            b.iter().map(|c| *c as u32).collect()
        }
    }

    fn width(&self, c: u32) -> f64 {
        self.widths.get(&c).copied().unwrap_or(self.dw) * self.unit
    }

    pub fn code_bytes(&self, c: u32) -> Vec<u8> {
        if self.wide { vec![(c >> 8) as u8, c as u8] } else { vec![c as u8] }
    }

    /// Codes for `text` in this font (`None` = plain gap), or nothing if a character isn't available.
    pub fn encode(&self, text: &str, used: Option<&HashSet<u32>>) -> Option<Vec<(Option<u32>, f64)>> {
        if self.type3 {
            return None;
        }
        // Without a font file any character of the encoding works. With one, trust the
        // whole table only if the font wasn't cut down to the characters in use.
        let ok = |c: u32| !self.embedded || (!self.subset && !self.wide) || used.is_some_and(|u| u.contains(&c));
        let mut rev: HashMap<&str, u32> = HashMap::new();
        for (c, s) in &self.map {
            if ok(*c) && self.width(*c) > 0.0 {
                let e = rev.entry(s.as_str()).or_insert(*c);
                *e = (*e).min(*c);
            }
        }
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(ch) = rest.chars().next() {
            // Longest first, so "ffi" uses its ligature when the font has one.
            let hit = (1..=3).rev().find_map(|n| {
                let end = rest.char_indices().map(|x| x.0).chain([rest.len()]).nth(n)?;
                rev.get(&rest[..end]).map(|c| (*c, end))
            });
            match hit {
                Some((c, end)) => {
                    out.push((Some(c), self.width(c)));
                    rest = &rest[end..];
                }
                None if ch == ' ' => {
                    out.push((None, 0.26));
                    rest = &rest[1..];
                }
                None => return None,
            }
        }
        Some(out)
    }
}

#[derive(Clone)]
struct Gs {
    ctm: M,
    font: Option<(Vec<u8>, Arc<Font>)>,
    size: f64,
    tc: f64,
    tw: f64,
    th: f64,
    tl: f64,
    rise: f64,
    mode: i64,
    color: [f32; 3],
    tint: bool,
}

struct Walk<'a> {
    doc: &'a Document,
    runs: Vec<Run>,
    used: HashMap<Vec<u8>, HashSet<u32>>,
    fonts: HashMap<ObjectId, Arc<Font>>,
    budget: usize,
    images: Vec<[f64; 4]>,
    /// Advance of each text operator in thousandths of the font size, for blanking it out.
    pub adv: HashMap<usize, f64>,
}

fn cmyk(c: f64, m: f64, y: f64, k: f64) -> [f32; 3] {
    [c, m, y].map(|v| ((1.0 - v) * (1.0 - k)) as f32)
}

impl<'a> Walk<'a> {
    fn font(&mut self, res: Option<&'a Dictionary>, name: &[u8]) -> Option<Arc<Font>> {
        let fonts = get_dict(self.doc, res?, b"Font")?;
        let o = fonts.get(name).ok()?;
        let id = o.as_reference().ok();
        if let Some(f) = id.and_then(|i| self.fonts.get(&i)) {
            return Some(f.clone());
        }
        let f = Arc::new(Font::load(self.doc, deref(self.doc, o).as_dict().ok()?));
        if let Some(i) = id {
            self.fonts.insert(i, f.clone());
        }
        Some(f)
    }

    fn run(&mut self, ops: &[Operation], res: Option<&'a Dictionary>, start: Gs, depth: u32) {
        let mut gs = start;
        let mut stack = Vec::new();
        let (mut tm, mut tlm) = (M::ID, M::ID);
        for (i, op) in ops.iter().enumerate() {
            if self.budget == 0 {
                return;
            }
            self.budget -= 1;
            let a = &op.operands;
            let n = |k: usize| a.get(k).map_or(0.0, num);
            let mut show: Option<Vec<&Object>> = None;
            match op.operator.as_str() {
                "q" if stack.len() < 10_000 => stack.push(gs.clone()),
                "Q" => {
                    if let Some(g) = stack.pop() {
                        gs = g;
                    }
                }
                "cm" if a.len() >= 6 => gs.ctm = M([n(0), n(1), n(2), n(3), n(4), n(5)]).then(gs.ctm),
                "BT" => (tm, tlm) = (M::ID, M::ID),
                "Tf" => {
                    if let Some(Object::Name(k)) = a.first() {
                        gs.font = self.font(res, k).map(|f| (k.clone(), f));
                    }
                    gs.size = n(1);
                }
                "gs" => {
                    // A graphics state dictionary may also carry a font.
                    let f = a
                        .first()
                        .and_then(|o| o.as_name().ok())
                        .and_then(|k| get_dict(self.doc, get_dict(self.doc, res?, b"ExtGState")?, k))
                        .and_then(|d| get(self.doc, d, b"Font")?.as_array().ok());
                    if let Some([f, s]) = f.map(|v| v.as_slice()) {
                        if let Ok(d) = deref(self.doc, f).as_dict() {
                            gs.font = Some((Vec::new(), Arc::new(Font::load(self.doc, d))));
                            gs.size = num(deref(self.doc, s));
                        }
                    }
                }
                "Tc" => gs.tc = n(0),
                "Tw" => gs.tw = n(0),
                "Tz" => gs.th = n(0) / 100.0,
                "TL" => gs.tl = n(0),
                "Ts" => gs.rise = n(0),
                "Tr" => gs.mode = n(0) as i64,
                "Td" | "TD" => {
                    if op.operator == "TD" {
                        gs.tl = -n(1);
                    }
                    tlm = M([1.0, 0.0, 0.0, 1.0, n(0), n(1)]).then(tlm);
                    tm = tlm;
                }
                "Tm" if a.len() >= 6 => {
                    tlm = M([n(0), n(1), n(2), n(3), n(4), n(5)]);
                    tm = tlm;
                }
                "T*" | "'" | "\"" => {
                    if op.operator == "\"" {
                        gs.tw = n(0);
                        gs.tc = n(1);
                    }
                    tlm = M([1.0, 0.0, 0.0, 1.0, 0.0, -gs.tl]).then(tlm);
                    tm = tlm;
                    if op.operator != "T*" {
                        show = a.last().map(|o| vec![o]);
                    }
                }
                "Tj" => show = a.first().map(|o| vec![o]),
                "TJ" => show = a.first().and_then(|o| o.as_array().ok()).map(|v| v.iter().collect()),
                "g" => (gs.color, gs.tint) = ([n(0) as f32; 3], false),
                "rg" => (gs.color, gs.tint) = ([n(0) as f32, n(1) as f32, n(2) as f32], false),
                "k" => (gs.color, gs.tint) = (cmyk(n(0), n(1), n(2), n(3)), false),
                "cs" => {
                    let name = a.first().and_then(|o| o.as_name().ok()).unwrap_or(b"");
                    let cs = res.and_then(|r| get_dict(self.doc, r, b"ColorSpace")).and_then(|d| get(self.doc, d, name));
                    gs.tint = matches!(cs, Some(Object::Array(v)) if v.first().and_then(|o| o.as_name().ok()) == Some(b"Separation"));
                    gs.color = [0.0; 3];
                }
                "sc" | "scn" => {
                    let nums = a.iter().filter(|o| matches!(o, Object::Integer(_) | Object::Real(_))).count();
                    match nums {
                        1 if gs.tint => gs.color = [1.0 - n(0) as f32; 3],
                        1 => gs.color = [n(0) as f32; 3],
                        3 => gs.color = [n(0) as f32, n(1) as f32, n(2) as f32],
                        4 => gs.color = cmyk(n(0), n(1), n(2), n(3)),
                        _ => {}
                    }
                }
                "BI" if self.images.len() < 5000 => self.images.push(gs.ctm.bbox([0.0, 0.0, 1.0, 1.0])),
                "Do" if depth < 8 => {
                    let x = a
                        .first()
                        .and_then(|o| o.as_name().ok())
                        .and_then(|k| get(self.doc, get_dict(self.doc, res?, b"XObject")?, k));
                    if let Some(Object::Stream(s)) = x {
                        match get(self.doc, &s.dict, b"Subtype").and_then(|o| o.as_name().ok()) {
                            Some(b"Form") => self.form(s, res, &gs, depth),
                            Some(b"Image") if self.images.len() < 5000 => self.images.push(gs.ctm.bbox([0.0, 0.0, 1.0, 1.0])),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            let Some(items) = show else { continue };
            let Some((key, font)) = gs.font.clone() else { continue };
            let fs = gs.size;
            let trm = M([fs * gs.th, 0.0, 0.0, fs, 0.0, gs.rise]).then(tm).then(gs.ctm);
            let mut x = 0.0; // ems
            let mut chars: Vec<Ch> = Vec::new();
            for it in items {
                match it {
                    Object::String(b, _) => {
                        for c in font.codes(b) {
                            if depth == 0 {
                                self.used.entry(key.clone()).or_default().insert(c);
                            }
                            let w = font.width(c);
                            let s = font.map.get(&c).cloned().unwrap_or_else(|| "\u{fffd}".into());
                            chars.push(Ch { s, code: Some(c), x0: x, x1: x + w });
                            x += w;
                            if fs != 0.0 {
                                x += (gs.tc + if c == 32 && !font.wide { gs.tw } else { 0.0 }) / fs;
                            }
                        }
                    }
                    o => {
                        let d = -num(o) / 1000.0;
                        if d > 0.13 && chars.last().is_some_and(|c| !c.s.ends_with(' ')) {
                            chars.push(Ch { s: " ".into(), code: None, x0: x, x1: x + d });
                        }
                        x += d;
                    }
                }
            }
            tm = M([1.0, 0.0, 0.0, 1.0, x * fs * gs.th, 0.0]).then(tm);
            if depth == 0 {
                self.adv.insert(i, x * 1000.0);
            }
            if chars.is_empty() || fs == 0.0 || x.is_nan() {
                continue;
            }
            self.runs.push(Run {
                op: (depth == 0).then_some(i),
                m: trm,
                chars,
                width: x,
                font_key: key,
                font,
                color: gs.color,
                hidden: gs.mode == 3 || gs.mode == 7,
            });
        }
    }

    fn form(&mut self, s: &'a Stream, parent: Option<&'a Dictionary>, gs: &Gs, depth: u32) {
        let Ok(data) = s.get_plain_content_with_limit(MAX_STREAM) else { return };
        let Ok(c) = Content::decode(&data) else { return };
        let mut g = gs.clone();
        if let Some(Object::Array(m)) = get(self.doc, &s.dict, b"Matrix") {
            if m.len() == 6 {
                let v: Vec<f64> = m.iter().map(|o| num(deref(self.doc, o))).collect();
                g.ctm = M([v[0], v[1], v[2], v[3], v[4], v[5]]).then(g.ctm);
            }
        }
        let res = get_dict(self.doc, &s.dict, b"Resources").or(parent);
        self.run(&c.operations, res, g, depth + 1);
    }
}

fn walk<'a>(doc: &'a Document, ops: &[Operation], res: Option<&'a Dictionary>) -> Walk<'a> {
    let mut w = Walk { doc, runs: vec![], used: HashMap::new(), fonts: HashMap::new(), budget: MAX_OPS, images: vec![], adv: HashMap::new() };
    let gs = Gs {
        ctm: M::ID,
        font: None,
        size: 0.0,
        tc: 0.0,
        tw: 0.0,
        th: 1.0,
        tl: 0.0,
        rise: 0.0,
        mode: 0,
        color: [0.0; 3],
        tint: false,
    };
    w.run(ops, res, gs, 0);
    w
}

/// Operator index → advance, for replacing a text operator with an equivalent gap.
pub fn advances(doc: &Document, ops: &[Operation], res: Option<&Dictionary>) -> HashMap<usize, f64> {
    walk(doc, ops, res).adv
}

pub fn page_text(doc: &Document, ops: &[Operation], res: Option<&Dictionary>) -> PageText {
    let w = walk(doc, ops, res);
    let mut lines: Vec<Line> = Vec::new();
    // Length of the run whose font represents the line.
    let mut best = 0.0;
    for r in w.runs {
        let em = |m: M| (m.0[0].hypot(m.0[1]), m.0[2].hypot(m.0[3]));
        let (rx, ry) = em(r.m);
        if rx < 1e-6 || ry < 1e-6 {
            continue;
        }
        let mut join = None;
        if let Some(l) = lines.last() {
            let (lx, ly) = em(l.m);
            let same_dir = (l.m.0[0] / lx - r.m.0[0] / rx).abs() < 0.02 && (l.m.0[1] / lx - r.m.0[1] / rx).abs() < 0.02;
            if same_dir && l.editable == r.op.is_some() && l.hidden == r.hidden && (ry / ly - 1.0).abs() < 0.35 {
                // Where the new run starts, in ems of the line.
                let (x, y) = l.m.inv().at(r.m.0[4], r.m.0[5]);
                let gap = x - l.width;
                if y.abs() < 0.3 && gap > -0.6 && gap < 1.4 {
                    join = Some((x, rx / lx, gap));
                }
            }
        }
        let w = r.width;
        if let Some((x, k, gap)) = join {
            let l = lines.last_mut().unwrap();
            if gap > 0.13 && !l.text.ends_with(' ') && !r.chars[0].s.starts_with(' ') {
                let piece = l.pieces.len() - 1;
                l.glyphs.push(Glyph { piece, code: None, at: l.xs.len(), len: 1, x0: l.width, x1: x });
                l.text.push(' ');
                l.xs.push((l.width as f32, x as f32));
            }
            l.add(r, x, k);
            if w > best {
                best = w;
                l.main = l.pieces.len() - 1;
            }
        } else {
            let mut l = Line {
                text: String::new(),
                xs: vec![],
                m: r.m,
                width: 0.0,
                ops: vec![],
                editable: r.op.is_some(),
                hidden: r.hidden,
                pieces: vec![],
                glyphs: vec![],
                main: 0,
            };
            l.add(r, 0.0, 1.0);
            best = w;
            lines.push(l);
        }
    }
    lines.retain(|l| !l.text.trim().is_empty());
    PageText { lines, used: w.used, images: w.images }
}
