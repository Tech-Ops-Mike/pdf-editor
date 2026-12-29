//! Loading, drawing and writing PDFs.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};

use crate::model::*;
use crate::text::{self, Line, PageText, Piece, deref, get, get_dict, num};

pub struct PageInfo {
    pub id: ObjectId,
    pub crop: [f64; 4],
    pub rot: i32,
    /// Page dictionary entries that may be inherited, resolved.
    res: Dictionary,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FieldKind {
    Text { multiline: bool },
    Choice,
    Check,
    Radio,
}

/// A fillable form field as it appears on a page.
#[derive(Clone)]
pub struct Field {
    pub widget: ObjectId,
    pub rect: [f64; 4],
    pub kind: FieldKind,
    pub value: String,
    /// Name of the "on" state for check boxes and radio buttons.
    pub on: String,
    pub options: Vec<String>,
    pub name: String,
    /// Identifies the group a radio button belongs to.
    pub parent: ObjectId,
}

pub struct Source {
    pub name: String,
    pub doc: Document,
    pdf: Pdf,
    pub pages: Vec<PageInfo>,
    pub was_encrypted: bool,
    pub signed: bool,
    /// How the file was protected, so copies can be protected the same way.
    lock: Option<lopdf::EncryptionState>,
    pub outline: Vec<Mark>,
}

/// A bookmark.
pub struct Mark {
    pub title: String,
    pub level: usize,
    pub page: Option<usize>,
}

/// Where a link on a page leads.
#[derive(Clone, PartialEq, Debug)]
pub enum LinkTo {
    Page(usize),
    Web(String),
}

/// What to do about a password when saving.
#[derive(Clone, PartialEq, Default)]
pub enum Lock {
    /// As the file was.
    #[default]
    Keep,
    Remove,
    Password(String),
}

pub enum LoadError {
    Password,
    Other(String),
}

pub type Picture8 = (usize, usize, Vec<u8>);

fn inherited<'a>(doc: &'a Document, page: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    let mut d = page;
    for _ in 0..64 {
        if let Some(o) = get(doc, d, key) {
            return Some(o);
        }
        d = get(doc, d, b"Parent")?.as_dict().ok()?;
    }
    None
}

fn rect_of(doc: &Document, o: &Object) -> Option<[f64; 4]> {
    let a = o.as_array().ok()?;
    if a.len() < 4 {
        return None;
    }
    let v: Vec<f64> = a.iter().map(|o| num(deref(doc, o))).collect();
    let r = [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])];
    (r[2] - r[0] > 0.5 && r[3] - r[1] > 0.5).then_some(r)
}

fn guard<T>(f: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).ok()
}

impl Source {
    pub fn load(name: String, bytes: Vec<u8>, password: Option<&str>) -> Result<Source, LoadError> {
        guard(|| Self::load_inner(name, bytes, password))
            .unwrap_or_else(|| Err(LoadError::Other("This file is damaged and couldn't be read.".into())))
    }

    fn load_inner(name: String, bytes: Vec<u8>, password: Option<&str>) -> Result<Source, LoadError> {
        let bad = |e: String| LoadError::Other(format!("This file couldn't be read as a PDF ({e})."));
        let mut doc = match password {
            Some(p) => Document::load_mem_with_options(&bytes, lopdf::LoadOptions::with_password(p)),
            None => Document::load_mem(&bytes),
        }
        .map_err(|e| {
            let s = format!("{e:?} {e}").to_lowercase();
            if s.contains("password") || s.contains("decrypt") { LoadError::Password } else { bad(e.to_string()) }
        })?;
        if doc.is_encrypted() {
            return Err(LoadError::Password);
        }
        let was_encrypted = doc.was_encrypted();
        // Work on (and later save) a plain copy.
        let lock = doc.encryption_state.take();
        let bytes = if was_encrypted {
            let mut out = Vec::new();
            doc.save_to(&mut out).map_err(|e| bad(e.to_string()))?;
            out
        } else {
            bytes
        };
        let pdf = Pdf::new(bytes).map_err(|e| bad(format!("{e:?}")))?;
        let mut pages = Vec::new();
        for id in doc.page_iter() {
            let Ok(d) = doc.get_dictionary(id) else { continue };
            let media = inherited(&doc, d, b"MediaBox").and_then(|o| rect_of(&doc, o)).unwrap_or([0.0, 0.0, 612.0, 792.0]);
            let c = inherited(&doc, d, b"CropBox").and_then(|o| rect_of(&doc, o)).unwrap_or(media);
            let mut crop = [c[0].max(media[0]), c[1].max(media[1]), c[2].min(media[2]), c[3].min(media[3])];
            if crop[2] - crop[0] < 1.0 || crop[3] - crop[1] < 1.0 {
                crop = media;
            }
            let rot = inherited(&doc, d, b"Rotate").map_or(0.0, num) as i32;
            let res = inherited(&doc, d, b"Resources").and_then(|o| o.as_dict().ok()).cloned().unwrap_or_default();
            pages.push(PageInfo { id, crop, rot: (rot / 90 * 90).rem_euclid(360), res });
        }
        if pages.is_empty() {
            return Err(LoadError::Other("This PDF has no pages.".into()));
        }
        if pdf.pages().len() != pages.len() {
            return Err(LoadError::Other("This PDF's page list is damaged.".into()));
        }
        let signed = doc
            .catalog()
            .ok()
            .and_then(|c| get_dict(&doc, c, b"AcroForm"))
            .and_then(|a| get(&doc, a, b"SigFlags"))
            .map_or(0.0, num) as i64
            & 1
            != 0;
        let mut s = Source { name, doc, pdf, pages, was_encrypted, signed, lock, outline: vec![] };
        s.outline = guard(|| s.read_outline()).unwrap_or_default();
        Ok(s)
    }

    pub fn blank(w: f64, h: f64) -> Source {
        let mut doc = Document::with_version("1.7");
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Resources" => Dictionary::new(),
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(w), Object::Real(h)],
        });
        doc.objects.insert(pages, dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into());
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", cat);
        let mut b = Vec::new();
        doc.save_to(&mut b).expect("writing to memory");
        match Source::load("Blank page".into(), b, None) {
            Ok(s) => s,
            Err(_) => unreachable!("a generated blank page is valid"),
        }
    }

    fn operations(&self, idx: usize) -> Vec<Operation> {
        let data = self.doc.get_page_content_with_limit(self.pages[idx].id, text::MAX_STREAM).unwrap_or_default();
        Content::decode(&data).map(|c| c.operations).unwrap_or_default()
    }

    pub fn text(&self, idx: usize) -> PageText {
        guard(|| text::page_text(&self.doc, &self.operations(idx), Some(&self.pages[idx].res)))
            .unwrap_or(PageText { lines: vec![], used: HashMap::new(), images: vec![] })
    }

    /// Whether whoever protected the file ruled out changing it.
    pub fn restricted(&self) -> bool {
        self.lock.as_ref().is_some_and(|l| !l.permissions().contains(lopdf::Permissions::MODIFIABLE))
    }

    fn page_at(&self, id: ObjectId) -> Option<usize> {
        self.pages.iter().position(|p| p.id == id)
    }

    /// Follow a destination in any of the forms the format allows.
    fn dest(&self, o: &Object, depth: u32) -> Option<usize> {
        if depth > 8 {
            return None;
        }
        match deref(&self.doc, o) {
            Object::Array(a) => match a.first()? {
                Object::Reference(id) => self.page_at(*id),
                n @ (Object::Integer(_) | Object::Real(_)) => Some(num(n) as usize).filter(|n| *n < self.pages.len()),
                _ => None,
            },
            Object::Dictionary(d) => self.dest(d.get(b"D").ok()?, depth + 1),
            Object::Name(n) | Object::String(n, _) => {
                let cat = self.doc.catalog().ok()?;
                if let Some(o) = get_dict(&self.doc, cat, b"Dests").and_then(|d| d.get(n).ok()) {
                    return self.dest(o, depth + 1);
                }
                let names = get_dict(&self.doc, get_dict(&self.doc, cat, b"Names")?, b"Dests")?;
                let mut todo = vec![names];
                for _ in 0..20_000 {
                    let node = todo.pop()?;
                    if let Some(Object::Array(v)) = get(&self.doc, node, b"Names") {
                        if let Some(p) = v.chunks_exact(2).find(|p| deref(&self.doc, &p[0]).as_str().is_ok_and(|k| k == n.as_slice())) {
                            return self.dest(&p[1], depth + 1);
                        }
                    }
                    if let Some(Object::Array(k)) = get(&self.doc, node, b"Kids") {
                        todo.extend(k.iter().filter_map(|o| deref(&self.doc, o).as_dict().ok()));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn target(&self, d: &Dictionary) -> Option<LinkTo> {
        if let Ok(o) = d.get(b"Dest") {
            return self.dest(o, 0).map(LinkTo::Page);
        }
        let a = get_dict(&self.doc, d, b"A")?;
        match get(&self.doc, a, b"S")?.as_name().ok()? {
            b"GoTo" => self.dest(a.get(b"D").ok()?, 0).map(LinkTo::Page),
            b"URI" => {
                let u = String::from_utf8_lossy(get(&self.doc, a, b"URI")?.as_str().ok()?).trim().to_string();
                // Nothing that could start a program or open a local file.
                let low = u.to_lowercase();
                let fine = ["https://", "http://", "mailto:"].iter().any(|p| low.starts_with(p));
                (fine && u.len() < 4000 && !u.chars().any(|c| c.is_control() || c == '"')).then_some(LinkTo::Web(u))
            }
            _ => None,
        }
    }

    pub fn links(&self, idx: usize) -> Vec<([f64; 4], LinkTo)> {
        let Ok(page) = self.doc.get_dictionary(self.pages[idx].id) else { return vec![] };
        let Some(Object::Array(a)) = get(&self.doc, page, b"Annots") else { return vec![] };
        a.iter()
            .filter_map(|o| deref(&self.doc, o).as_dict().ok())
            .filter(|d| get(&self.doc, d, b"Subtype").and_then(|o| o.as_name().ok()) == Some(b"Link"))
            .filter_map(|d| Some((rect_of(&self.doc, get(&self.doc, d, b"Rect")?)?, self.target(d)?)))
            .collect()
    }

    fn read_outline(&self) -> Vec<Mark> {
        let mut out = Vec::new();
        let first = self.doc.catalog().ok().and_then(|c| get_dict(&self.doc, c, b"Outlines")).and_then(|o| o.get(b"First").ok()?.as_reference().ok());
        let mut todo: Vec<(ObjectId, usize)> = first.map(|f| (f, 0)).into_iter().collect();
        let mut seen = HashSet::new();
        while let Some((id, level)) = todo.pop() {
            // Damaged files can loop, or claim millions of entries.
            if !seen.insert(id) || out.len() >= 5000 {
                continue;
            }
            let Ok(d) = self.doc.get_dictionary(id) else { continue };
            let title = get(&self.doc, d, b"Title").and_then(|o| lopdf::decode_text_string(o).ok()).unwrap_or_default();
            let page = match self.target(d) {
                Some(LinkTo::Page(p)) => Some(p),
                _ => None,
            };
            out.push(Mark { title: title.replace(char::is_control, " ").trim().to_string(), level: level.min(12), page });
            let next = |k: &[u8]| d.get(k).ok().and_then(|o| o.as_reference().ok());
            todo.extend(next(b"Next").map(|n| (n, level)));
            todo.extend(next(b"First").map(|n| (n, level + 1)));
        }
        out
    }

    pub fn fields(&self, idx: usize) -> Vec<Field> {
        let doc = &self.doc;
        let mut out = Vec::new();
        let Ok(page) = doc.get_dictionary(self.pages[idx].id) else { return out };
        let Some(Object::Array(annots)) = get(doc, page, b"Annots") else { return out };
        for a in annots {
            let Ok(id) = a.as_reference() else { continue };
            let Ok(d) = doc.get_dictionary(id) else { continue };
            if get(doc, d, b"Subtype").and_then(|o| o.as_name().ok()) != Some(b"Widget") {
                continue;
            }
            let Some(rect) = get(doc, d, b"Rect").and_then(|o| rect_of(doc, o)) else { continue };
            let ff = inherited(doc, d, b"Ff").map_or(0.0, num) as i64;
            let hidden = get(doc, d, b"F").map_or(0.0, num) as i64 & 2 != 0;
            if ff & 1 != 0 || hidden {
                continue; // read-only
            }
            let kind = match inherited(doc, d, b"FT").and_then(|o| o.as_name().ok()) {
                Some(b"Tx") => FieldKind::Text { multiline: ff & (1 << 12) != 0 },
                Some(b"Ch") => FieldKind::Choice,
                Some(b"Btn") if ff & (1 << 16) != 0 => continue,
                Some(b"Btn") if ff & (1 << 15) != 0 => FieldKind::Radio,
                Some(b"Btn") => FieldKind::Check,
                _ => continue,
            };
            let on = get_dict(doc, d, b"AP")
                .and_then(|a| get_dict(doc, a, b"N"))
                .and_then(|n| n.iter().map(|(k, _)| k).find(|k| *k != b"Off"))
                .map_or("Yes".into(), |k| String::from_utf8_lossy(k).to_string());
            let value = if matches!(kind, FieldKind::Check | FieldKind::Radio) {
                get(doc, d, b"AS").and_then(|o| o.as_name().ok()).map_or("Off".into(), |n| String::from_utf8_lossy(n).to_string())
            } else {
                match inherited(doc, d, b"V") {
                    Some(o @ Object::String(..)) => lopdf::decode_text_string(o).unwrap_or_default().replace("\r\n", "\n").replace('\r', "\n"),
                    _ => String::new(),
                }
            };
            let options = match inherited(doc, d, b"Opt") {
                Some(Object::Array(o)) if kind == FieldKind::Choice => o
                    .iter()
                    .filter_map(|o| match deref(doc, o) {
                        Object::Array(p) => p.last().and_then(|o| lopdf::decode_text_string(deref(doc, o)).ok()),
                        o => lopdf::decode_text_string(o).ok(),
                    })
                    .collect(),
                _ => vec![],
            };
            let parent = d.get(b"Parent").and_then(|o| o.as_reference()).unwrap_or(id);
            let name = inherited(doc, d, b"T").and_then(|o| lopdf::decode_text_string(o).ok()).unwrap_or_default();
            out.push(Field { name, widget: id, rect, kind, value, on, options, parent });
        }
        out
    }
}

/// Draw a page (existing content only, not the movable objects) at its original rotation.
pub fn render_page(ps: &PageState, scale: f32) -> Option<Picture8> {
    if ps.pristine() {
        return draw(&ps.src.pdf, ps.idx, scale);
    }
    let mut p = ps.clone();
    p.objs.clear();
    p.rot = 0;
    // Objects were just cleared, so there is nothing to flatten.
    let bytes = export(None, &[p]).ok()?;
    draw(&Pdf::new(bytes).ok()?, 0, scale)
}

fn draw(pdf: &Pdf, idx: usize, scale: f32) -> Option<Picture8> {
    guard(|| {
        let page = &pdf.pages()[idx];
        let (w, h) = page.render_dimensions();
        let s = scale.min(6000.0 / w.max(h)).max(1.0 / w.min(h));
        let cache = RenderCache::new();
        let px = hayro::render(
            page,
            &cache,
            &InterpreterSettings::default(),
            // Hinting snaps letters to whole pixels, which would make edits appear to shift.
            &RenderSettings { hinting: false, ..Default::default() },
            &PixmapSettings { x_scale: s, y_scale: s, bg_color: hayro::vello_cpu::color::palette::css::WHITE },
        );
        let (w, h) = (px.width() as usize, px.height() as usize);
        Some((w, h, px.data_as_u8_slice().to_vec()))
    })
    .flatten()
}

fn real(v: f64) -> Object {
    Object::Real((v * 10000.0).round() / 10000.0)
}

fn nums(v: &[f64]) -> Vec<Object> {
    v.iter().map(|v| real(*v)).collect()
}

fn op(name: &str, args: Vec<Object>) -> Operation {
    Operation::new(name, args)
}

fn rgb(c: [u8; 3]) -> Vec<Object> {
    c.iter().map(|v| real(*v as f64 / 255.0)).collect()
}

fn win_string(s: &str) -> Object {
    Object::String(s.chars().map(|c| winansi(c).unwrap_or(b'?')).collect(), StringFormat::Literal)
}

fn text_string(s: &str) -> Object {
    if s.is_ascii() {
        return Object::string_literal(s);
    }
    let mut b = vec![0xfe, 0xff];
    for u in s.encode_utf16() {
        b.extend(u.to_be_bytes());
    }
    Object::String(b, StringFormat::Hexadecimal)
}

fn stream(dict: Dictionary, data: Vec<u8>) -> Stream {
    let mut s = Stream::new(dict, data);
    let _ = s.compress();
    s
}

/// Everything that gets written on top of (or instead of) a page's content.
struct Painter<'a> {
    doc: &'a mut Document,
    ops: Vec<Operation>,
    fonts: Dictionary,
    gstates: Dictionary,
    xobjects: Dictionary,
}

impl Painter<'_> {
    fn new(doc: &mut Document) -> Painter<'_> {
        Painter { doc, ops: vec![], fonts: Dictionary::new(), gstates: Dictionary::new(), xobjects: Dictionary::new() }
    }

    fn push(&mut self, name: &str, args: Vec<Object>) {
        self.ops.push(op(name, args));
    }

    fn std_font(&mut self, f: StdFont) -> Object {
        let key = format!("PwF{}", f.index());
        if !self.fonts.has(key.as_bytes()) {
            let id = self.doc.add_object(std_font_dict(f));
            self.fonts.set(key.clone(), id);
        }
        Object::Name(key.into_bytes())
    }

    fn image(&mut self, p: &Picture) -> Object {
        let key = format!("PwIm{}", self.xobjects.len());
        let id = add_picture(self.doc, p);
        self.xobjects.set(key.clone(), id);
        Object::Name(key.into_bytes())
    }

    fn rect(&mut self, r: [f32; 4]) {
        self.push("re", nums(&[r[0] as f64, r[1] as f64, (r[2] - r[0]) as f64, (r[3] - r[1]) as f64]));
    }

    fn obj(&mut self, o: &Obj, crop: [f64; 4]) {
        self.push("q", vec![]);
        self.push("cm", nums(&view_to_user(crop, o.rot).0));
        match &o.kind {
            Kind::Text { text, size, font } => {
                let f = self.std_font(*font);
                let sz = *size as f64;
                self.push("rg", rgb(o.color));
                self.push("BT", vec![]);
                self.push("Tf", vec![f, real(sz)]);
                for (i, l) in text.split('\n').enumerate() {
                    let y = o.rect[1] as f64 + (i as f64 * LINE_HEIGHT + font.ascent()) * sz;
                    self.push("Tm", nums(&[1.0, 0.0, 0.0, -1.0, o.rect[0] as f64, y]));
                    self.push("Tj", vec![win_string(l)]);
                }
                self.push("ET", vec![]);
            }
            Kind::Highlight => {
                if !self.gstates.has(b"PwMul") {
                    self.gstates.set("PwMul", dictionary! { "Type" => "ExtGState", "BM" => "Multiply" });
                }
                self.push("gs", vec!["PwMul".into()]);
                self.push("rg", rgb(o.color));
                self.rect(o.rect);
                self.push("f", vec![]);
            }
            Kind::Box { filled } => {
                self.push(if *filled { "rg" } else { "RG" }, rgb(o.color));
                self.push("w", vec![real(o.width as f64)]);
                self.rect(o.rect);
                self.push(if *filled { "f" } else { "S" }, vec![]);
            }
            Kind::Cover | Kind::Redact => {
                let c = if matches!(o.kind, Kind::Cover) { o.color } else { [0, 0, 0] };
                self.push("rg", rgb(c));
                self.rect(o.rect);
                self.push("f", vec![]);
            }
            Kind::Ink { strokes, arrow } => {
                self.push("RG", rgb(o.color));
                self.push("w", vec![real(o.width as f64)]);
                self.push("J", vec![1.into()]);
                self.push("j", vec![1.into()]);
                for s in strokes {
                    let mut pts = s.clone();
                    if pts.len() == 1 {
                        pts.push([pts[0][0] + 0.01, pts[0][1]]);
                    }
                    for (i, p) in pts.iter().enumerate() {
                        self.push(if i == 0 { "m" } else { "l" }, nums(&[p[0] as f64, p[1] as f64]));
                    }
                    if *arrow && let [a, b] = pts[..] {
                        let [l, r] = arrow_head(a, b, o.width);
                        for (n, p) in [("m", l), ("l", b), ("l", r)] {
                            self.push(n, nums(&[p[0] as f64, p[1] as f64]));
                        }
                    }
                }
                self.push("S", vec![]);
            }
            Kind::Image(p) => {
                let n = self.image(p);
                let r = o.rect.map(|v| v as f64);
                self.push("cm", nums(&[r[2] - r[0], 0.0, 0.0, r[1] - r[3], r[0], r[3]]));
                self.push("Do", vec![n]);
            }
        }
        self.push("Q", vec![]);
    }

    /// Redraw a line of existing text with changes. Characters the user didn't touch keep
    /// their own glyph, font and spacing.
    fn edit(&mut self, e: &TextEdit, line: &Line, used: &HashMap<Vec<u8>, HashSet<u32>>) {
        let old: Vec<char> = line.text.chars().collect();
        let new: Vec<char> = e.text.chars().collect();
        let mut pre = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let room = old.len().min(new.len()) - pre;
        let mut suf = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();

        let near = |pre: usize| {
            let at = pre.saturating_sub(1);
            line.glyphs.iter().rfind(|g| g.at <= at && g.code.is_some()).map_or(line.main, |g| g.piece)
        };
        let snap = |pre: &mut usize, suf: &mut usize| {
            // Don't cut a ligature in half.
            for g in &line.glyphs {
                if g.at < *pre && g.at + g.len > *pre {
                    *pre = g.at;
                }
                let s = old.len() - *suf;
                if g.at < s && g.at + g.len > s {
                    *suf = old.len() - (g.at + g.len);
                }
            }
        };
        snap(&mut pre, &mut suf);
        let piece = &line.pieces[near(pre)];
        let mid = |pre: usize, suf: usize| new[pre..new.len() - suf].iter().collect::<String>();
        let none = HashSet::new();
        let codes = used.get(&piece.font_key).unwrap_or(&none);
        let mut own = (!piece.font_key.is_empty()).then(|| piece.font.encode(&mid(pre, suf), Some(codes))).flatten();
        if own.is_none() {
            // A missing letter would stick out inside a word, so switch fonts for whole words.
            while pre > 0 && old[pre - 1] != ' ' && new.get(pre).is_some_and(|c| *c != ' ') {
                pre -= 1;
            }
            while suf > 0 && old[old.len() - suf] != ' ' && new.len() > suf && new[new.len() - suf - 1] != ' ' {
                suf -= 1;
            }
            snap(&mut pre, &mut suf);
            own = None;
        }
        let std = piece.font.std;
        let middle = mid(pre, suf);
        let start = line.xs.get(pre).map_or(line.width, |x| x.0 as f64);
        let mid_w = match &own {
            Some(v) => v.iter().map(|c| c.1).sum::<f64>(),
            None => std.width(&encodable(&middle)),
        } * piece.k;

        self.push("q", vec![]);
        self.push("BT", vec![]);
        // Positions below are in line ems; this carries them to the page.
        let place = M([e.scale, 0.0, 0.0, e.scale, 0.0, 0.0]).then(line.m).then(M([1.0, 0.0, 0.0, 1.0, e.offset[0], e.offset[1]]));
        let to_line = line.m.inv();
        let color = |p: &Piece| e.color.unwrap_or(p.color.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8));

        let s_at = old.len() - suf;
        let s_x0 = line.xs.get(s_at).map_or(line.width, |x| x.0 as f64);
        let mut shift = start + mid_w - s_x0;
        // The new characters, drawn between what comes before and after so the line still
        // reads in order when the file is opened again.
        let mut fresh = None;
        if !middle.trim().is_empty() {
            let (f, items) = match own {
                Some(v) => {
                    let mut it = Vec::new();
                    let mut buf = Vec::new();
                    for (c, w) in v {
                        match c {
                            Some(c) => buf.extend(piece.font.code_bytes(c)),
                            None => {
                                it.push(Object::String(std::mem::take(&mut buf), StringFormat::Hexadecimal));
                                it.push(real(-w * 1000.0));
                            }
                        }
                    }
                    it.push(Object::String(buf, StringFormat::Hexadecimal));
                    (Object::Name(piece.font_key.clone()), it)
                }
                None => (self.std_font(std), vec![win_string(&middle)]),
            };
            let m = M([1.0, 0.0, 0.0, 1.0, (start - piece.x) / piece.k, 0.0]).then(piece.m).then(to_line).then(place);
            fresh = Some((f, m, color(piece), items));
        }
        let mut i = 0;
        while i < line.glyphs.len() {
            let g = &line.glyphs[i];
            if g.at >= s_at && let Some((f, m, c, items)) = fresh.take() {
                self.show(f, m, c, items);
            }
            let in_pre = g.at + g.len <= pre;
            let in_suf = g.at >= s_at;
            if g.code.is_none() || !(in_pre || in_suf) {
                // Text beyond a wide gap is another column: leave it where it was.
                if in_suf && g.x1 - g.x0 > 0.9 && g.x1 >= g.x0 + shift {
                    shift = 0.0;
                }
                i += 1;
                continue;
            }
            let p = &line.pieces[g.piece];
            let dx = if in_suf { shift } else { 0.0 };
            let mut items = Vec::new();
            let mut buf = Vec::new();
            let mut pen = g.x0;
            let first = g.x0;
            while let Some(h) = line.glyphs.get(i) {
                let (Some(c), true) = (h.code, h.piece == g.piece && (h.at >= s_at) == in_suf && (in_suf || h.at + h.len <= pre)) else {
                    break;
                };
                let gap = (h.x0 - pen) / p.k * 1000.0;
                if gap.abs() > 0.5 {
                    items.push(Object::String(std::mem::take(&mut buf), StringFormat::Hexadecimal));
                    items.push(real(-gap));
                }
                buf.extend(p.font.code_bytes(c));
                pen = h.x1;
                i += 1;
            }
            items.push(Object::String(buf, StringFormat::Hexadecimal));
            let m = M([1.0, 0.0, 0.0, 1.0, (first - p.x) / p.k, 0.0])
                .then(p.m)
                .then(to_line)
                .then(M([1.0, 0.0, 0.0, 1.0, dx, 0.0]))
                .then(place);
            self.show(Object::Name(p.font_key.clone()), m, color(p), items);
        }
        if let Some((f, m, c, items)) = fresh {
            self.show(f, m, c, items);
        }
        self.push("ET", vec![]);
        self.push("Q", vec![]);
    }

    /// `m` maps a unit em square; keep a real font size in the file rather than size 1.
    fn show(&mut self, font: Object, m: M, color: [u8; 3], items: Vec<Object>) {
        let sz = m.0[2].hypot(m.0[3]).max(0.01);
        let mut t = m.0;
        for v in &mut t[..4] {
            *v /= sz;
        }
        self.push("rg", rgb(color));
        self.push("Tf", vec![font, real(sz)]);
        self.push("Tm", nums(&t));
        self.push("TJ", vec![Object::Array(items)]);
    }
}

fn std_font_dict(f: StdFont) -> Dictionary {
    dictionary! {
        "Type" => "Font", "Subtype" => "Type1",
        "BaseFont" => f.pdf_name(), "Encoding" => "WinAnsiEncoding",
    }
}

pub fn arrow_head(a: [f32; 2], b: [f32; 2], width: f32) -> [[f32; 2]; 2] {
    let ang = (b[1] - a[1]).atan2(b[0] - a[0]);
    let len = 6.0 + width * 3.0;
    [2.6f32, -2.6].map(|d| [b[0] + len * (ang + d).cos(), b[1] + len * (ang + d).sin()])
}

fn add_picture(doc: &mut Document, p: &Picture) -> ObjectId {
    let base = |cs: &str| {
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => p.w as i64, "Height" => p.h as i64,
            "ColorSpace" => cs, "BitsPerComponent" => 8,
        }
    };
    if let Some(j) = &p.jpeg {
        let mut d = base("DeviceRGB");
        d.set("Filter", "DCTDecode");
        return doc.add_object(Stream::new(d, j.clone()).with_compression(false));
    }
    let mut d = base("DeviceRGB");
    if p.rgba.chunks_exact(4).any(|c| c[3] != 255) {
        let a = p.rgba.chunks_exact(4).map(|c| c[3]).collect();
        let m = doc.add_object(stream(base("DeviceGray"), a));
        d.set("SMask", m);
    }
    let c = p.rgba.chunks_exact(4).flat_map(|c| [c[0], c[1], c[2]]).collect();
    doc.add_object(stream(d, c))
}

/// Copies objects between documents, keeping shared things shared.
struct Importer<'a> {
    from: &'a Document,
    /// Pages of `from`; references to them from elsewhere are cut, or one page would drag in the rest.
    pages: HashSet<ObjectId>,
    map: HashMap<ObjectId, ObjectId>,
}

impl Importer<'_> {
    fn new(src: &Source) -> Importer<'_> {
        Importer { from: &src.doc, pages: src.pages.iter().map(|p| p.id).collect(), map: HashMap::new() }
    }

    fn page(&mut self, to: &mut Document, id: ObjectId) -> ObjectId {
        let new = to.new_object_id();
        self.map.insert(id, new);
        let mut d = self.from.get_dictionary(id).cloned().unwrap_or_default();
        d.remove(b"Parent");
        d.remove(b"StructParents");
        d.remove(b"B");
        let mut todo = Vec::new();
        let mut o = Object::Dictionary(d);
        self.remap(to, &mut o, &mut todo);
        to.objects.insert(new, o);
        while let Some((old, new)) = todo.pop() {
            let mut o = self.from.get_object(old).cloned().unwrap_or(Object::Null);
            self.remap(to, &mut o, &mut todo);
            to.objects.insert(new, o);
        }
        new
    }

    /// Copy one value and everything it refers to.
    fn bring(&mut self, to: &mut Document, mut o: Object) -> Object {
        let mut todo = Vec::new();
        self.remap(to, &mut o, &mut todo);
        while let Some((old, new)) = todo.pop() {
            let mut o = self.from.get_object(old).cloned().unwrap_or(Object::Null);
            self.remap(to, &mut o, &mut todo);
            to.objects.insert(new, o);
        }
        o
    }

    fn remap(&mut self, to: &mut Document, o: &mut Object, todo: &mut Vec<(ObjectId, ObjectId)>) {
        match o {
            Object::Reference(id) => {
                if let Some(n) = self.map.get(id) {
                    *o = Object::Reference(*n);
                } else if self.pages.contains(id) {
                    *o = Object::Null;
                } else {
                    let n = to.new_object_id();
                    self.map.insert(*id, n);
                    todo.push((*id, n));
                    *o = Object::Reference(n);
                }
            }
            Object::Array(a) => a.iter_mut().for_each(|o| self.remap(to, o, todo)),
            Object::Dictionary(d) => d.iter_mut().for_each(|(_, o)| self.remap(to, o, todo)),
            Object::Stream(s) => s.dict.iter_mut().for_each(|(_, o)| self.remap(to, o, todo)),
            _ => {}
        }
    }
}

/// Write out `pages`. With `base`, bookmarks, form definitions, metadata and so on of that
/// document are kept; without, the result holds the pages alone.
pub fn export(base: Option<&Arc<Source>>, pages: &[PageState]) -> Result<Vec<u8>, String> {
    export_locked(base, pages, &Lock::Keep)
}

/// As `export`, choosing what happens to password protection.
pub fn export_locked(base: Option<&Arc<Source>>, pages: &[PageState], lock: &Lock) -> Result<Vec<u8>, String> {
    guard(|| export_inner(base, pages, true, lock)).unwrap_or_else(|| Err("Something in this PDF couldn't be processed.".into()))
}

/// Encrypt with a new password, using 256-bit AES.
fn protect_with(doc: &mut Document, password: &str) -> Result<(), String> {
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| format!("Windows couldn't supply a random key, so nothing was saved ({e})."))?;
    let aes: Arc<dyn lopdf::encryption::crypt_filters::CryptFilter> = Arc::new(lopdf::encryption::crypt_filters::Aes256CryptFilter);
    let state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), aes)]),
        file_encryption_key: &key,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: password,
        user_password: password,
        permissions: lopdf::Permissions::all(),
    })
    .map_err(|e| format!("That password can't be used ({e})."))?;
    doc.encrypt(&state).map_err(|e| format!("The password couldn't be set, so nothing was saved ({e})."))
}

/// A new PDF with just these pages. If they come from protected files, the copy keeps the
/// protection of the first one.
pub fn extract(pages: &[PageState]) -> Result<Vec<u8>, String> {
    guard(|| {
        let mut out = export_inner(None, pages, true, &Lock::Keep)?;
        if let Some(src) = pages.iter().map(|p| &p.src).find(|s| s.lock.is_some()) {
            let mut doc = Document::load_mem(&out).map_err(|e| e.to_string())?;
            protect(&mut doc, src)?;
            out.clear();
            doc.save_to(&mut out).map_err(|e| e.to_string())?;
        }
        Ok(out)
    })
    .unwrap_or_else(|| Err("Something in this PDF couldn't be processed.".into()))
}

/// Encrypt with the same passwords and permissions `src` had.
fn protect(doc: &mut Document, src: &Source) -> Result<(), String> {
    let Some(lock) = &src.lock else { return Ok(()) };
    // Older protection derives its key from the file identifier, so that must match too.
    if let Ok(id) = src.doc.trailer.get(b"ID") {
        doc.trailer.set("ID", deref(&src.doc, id).clone());
    }
    doc.encrypt(lock).map_err(|e| format!("The password protection couldn't be kept, so nothing was saved ({e})."))
}

/// The pages as a fresh, unprotected document with every change applied, for converting.
/// Form entries become ordinary text.
/// When `forms` is set, fillable boxes are left out instead, for the caller to recreate.
pub fn settled(pages: &[PageState], forms: bool) -> Result<Arc<Source>, String> {
    let mut b = guard(|| export_inner(None, pages, true, &Lock::Keep)).unwrap_or_else(|| Err("Something in this PDF couldn't be processed.".into()))?;
    let mut doc = Document::load_mem(&b).map_err(|e| e.to_string())?;
    if guard(|| bake_forms(&mut doc, forms)).is_some_and(|r| r.is_ok()) {
        let mut out = Vec::new();
        if doc.save_to(&mut out).is_ok() {
            b = out;
        }
    }
    Source::load("copy".into(), b, None).map(Arc::new).map_err(|e| match e {
        LoadError::Other(s) => s,
        LoadError::Password => "This file is protected.".into(),
    })
}

/// Move the look of each form field into the page itself.
fn bake_forms(doc: &mut Document, skip_fillable: bool) -> lopdf::Result<()> {
    let ids: Vec<ObjectId> = doc.page_iter().collect();
    for pid in ids {
        let mut ops = Vec::new();
        let mut add = Dictionary::new();
        for (i, w) in widgets(doc, pid).into_iter().enumerate() {
            let d = doc.get_dictionary(w)?;
            let ff = inherited(doc, d, b"Ff").map_or(0.0, num) as i64;
            let ft = inherited(doc, d, b"FT").and_then(|o| o.as_name().ok()).unwrap_or(b"");
            if skip_fillable && ff & 1 == 0 && (ft == b"Tx" || ft == b"Ch" || (ft == b"Btn" && ff & (1 << 16) == 0)) {
                continue;
            }
            if get(doc, d, b"F").map_or(0.0, num) as i64 & 2 != 0 {
                continue;
            }
            let Some(r) = get(doc, d, b"Rect").and_then(|o| rect_of(doc, o)) else { continue };
            let Some(n) = get_dict(doc, d, b"AP").and_then(|a| a.get(b"N").ok()) else { continue };
            // Buttons have one look per state.
            let look = match deref(doc, n) {
                Object::Dictionary(states) => {
                    let on = get(doc, d, b"AS").and_then(|o| o.as_name().ok()).unwrap_or(b"Off");
                    states.get(on).ok()
                }
                _ => Some(n),
            };
            let Some(id) = look.and_then(|o| o.as_reference().ok()) else { continue };
            let Ok(s) = doc.get_object(id).and_then(|o| o.as_stream()) else { continue };
            let Some(b) = get(doc, &s.dict, b"BBox").and_then(|o| rect_of(doc, o)) else { continue };
            let (sx, sy) = ((r[2] - r[0]) / (b[2] - b[0]), (r[3] - r[1]) / (b[3] - b[1]));
            let key = format!("PwFld{i}");
            ops.push(op("q", vec![]));
            ops.push(op("cm", nums(&[sx, 0.0, 0.0, sy, r[0] - b[0] * sx, r[1] - b[1] * sy])));
            ops.push(op("Do", vec![key.as_str().into()]));
            ops.push(op("Q", vec![]));
            add.set(key, id);
        }
        if ops.is_empty() {
            continue;
        }
        for id in add.iter().filter_map(|(_, o)| o.as_reference().ok()).collect::<Vec<_>>() {
            if let Ok(s) = doc.get_object_mut(id).and_then(|o| o.as_stream_mut()) {
                s.dict.set("Type", "XObject");
                s.dict.set("Subtype", "Form");
            }
        }
        let page = doc.get_dictionary(pid)?.clone();
        let mut data = b"q\n".to_vec();
        data.extend(doc.get_page_content_with_limit(pid, text::MAX_STREAM)?);
        data.extend(b"\nQ\n");
        data.extend(Content { operations: ops }.encode()?);
        let c = doc.add_object(stream(Dictionary::new(), data));
        let mut res = get_dict(doc, &page, b"Resources").cloned().unwrap_or_default();
        let mut x = get_dict(doc, &res, b"XObject").cloned().unwrap_or_default();
        for (k, v) in add.iter() {
            x.set(k.clone(), v.clone());
        }
        res.set("XObject", x);
        let p = doc.get_dictionary_mut(pid)?;
        p.set("Resources", res);
        p.set("Contents", c);
        p.remove(b"Annots");
    }
    Ok(())
}

/// `flatten` turns pages with redactions into pictures; without it they are only drawn over.
fn export_inner(base: Option<&Arc<Source>>, pages: &[PageState], flatten: bool, lock: &Lock) -> Result<Vec<u8>, String> {
    let err = |e: lopdf::Error| e.to_string();
    let mut doc = match base {
        Some(b) => b.doc.clone(),
        None => {
            let mut d = Document::with_version("1.7");
            let c = d.add_object(dictionary! { "Type" => "Catalog" });
            d.trailer.set("Root", c);
            d
        }
    };
    if doc.version.as_str() < "1.5" {
        doc.version = "1.5".into();
    }
    let same = |a: &Arc<Source>, b: &Arc<Source>| Arc::ptr_eq(a, b);
    let mut taken = HashSet::new();
    let mut importers: Vec<(Arc<Source>, HashMap<ObjectId, ObjectId>, HashSet<usize>)> = Vec::new();
    let tree = doc.new_object_id();
    let mut kids = Vec::new();
    let mut gone_widgets = HashSet::new();
    let mut fresh_widgets: Vec<Object> = Vec::new();
    let mut redacted = false;

    for ps in pages {
        let info = &ps.src.pages[ps.idx];
        let in_place = base.is_some_and(|b| same(b, &ps.src)) && taken.insert(ps.idx);
        let empty = HashMap::new();
        let (pid, map) = if in_place {
            (info.id, empty)
        } else {
            // The same page twice from one file needs its own copy of everything.
            let slot = importers.iter().position(|(s, _, used)| same(s, &ps.src) && !used.contains(&ps.idx));
            let slot = slot.unwrap_or_else(|| {
                importers.push((ps.src.clone(), HashMap::new(), HashSet::new()));
                importers.len() - 1
            });
            let (src, map, used) = &mut importers[slot];
            used.insert(ps.idx);
            let mut im = Importer::new(src);
            im.map = std::mem::take(map);
            let id = im.page(&mut doc, info.id);
            *map = im.map;
            (id, map.clone())
        };
        let has_redaction = ps.objs.iter().any(|o| matches!(o.kind, Kind::Redact));
        if has_redaction && flatten {
            redacted = true;
            // The page becomes a picture, but form boxes away from the redactions stay fillable.
            let (keep, gone): (Vec<_>, Vec<_>) = widgets(&doc, pid).into_iter().partition(|w| !covered(&doc, *w, ps));
            if in_place {
                gone_widgets.extend(gone);
            }
            for (w, v) in &ps.fields {
                let id = map.get(w).copied().unwrap_or(*w);
                if keep.contains(&id) {
                    set_field(&mut doc, id, v).map_err(err)?;
                }
            }
            let mut new = flattened(&mut doc, ps)?;
            let refs: Vec<Object> = keep.into_iter().map(Object::Reference).collect();
            if !in_place {
                fresh_widgets.extend(refs.iter().cloned());
            }
            new.set("Annots", refs);
            doc.objects.insert(pid, new.into());
        } else {
            write_page(&mut doc, pid, ps, &map).map_err(err)?;
            if flatten && !in_place {
                fresh_widgets.extend(widgets(&doc, pid).into_iter().map(Object::Reference));
            }
        }
        doc.get_dictionary_mut(pid).map_err(err)?.set("Parent", tree);
        kids.push(Object::Reference(pid));
    }

    // Fonts the inserted form boxes use, so they look right when filled in later.
    let mut form_fonts = Dictionary::new();
    if !fresh_widgets.is_empty() {
        for (src, map, _) in &mut importers {
            let dr = src.doc.catalog().ok().and_then(|c| get_dict(&src.doc, c, b"AcroForm")).and_then(|a| get_dict(&src.doc, a, b"DR"));
            let Some(f) = dr.and_then(|d| get_dict(&src.doc, d, b"Font")) else { continue };
            let mut im = Importer::new(src);
            im.map = std::mem::take(map);
            let f = im.bring(&mut doc, Object::Dictionary(f.clone()));
            *map = im.map;
            if let Object::Dictionary(f) = f {
                for (k, v) in f.iter().filter(|(k, _)| !form_fonts.has(k)).map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>() {
                    form_fonts.set(k, v);
                }
            }
        }
    }
    if let Some(b) = base {
        let mut removed = false;
        for (i, p) in b.pages.iter().enumerate() {
            if !taken.contains(&i) {
                removed = true;
                gone_widgets.extend(widgets(&doc, p.id));
                // Blank the object itself: bookmarks may still point here, and the
                // page's content must not survive in the file.
                doc.objects.insert(p.id, Object::Null);
            }
        }
        drop_fields(&mut doc, &gone_widgets);
        let moved = removed || pages.len() != b.pages.len() || pages.iter().enumerate().any(|(i, p)| p.idx != i);
        let edited = pages.iter().any(|p| !p.edits.is_empty());
        let cat = doc.catalog_mut().map_err(err)?;
        if removed || redacted || edited {
            // Accessibility tags can repeat page text word for word.
            cat.remove(b"StructTreeRoot");
            cat.remove(b"MarkInfo");
        }
        // Adobe's "extended features" seal. It breaks with any change, and Acrobat then
        // refuses to let anyone fill in the form; without it the boxes work normally.
        cat.remove(b"Perms");
        if moved {
            cat.remove(b"PageLabels");
        }
        if redacted {
            // Descriptions and editors' private working copies can repeat what was removed.
            cat.remove(b"Metadata");
            cat.remove(b"PieceInfo");
        }
        if redacted || pages.iter().any(|p| !p.fields.is_empty()) {
            edit_acroform(&mut doc, |a| {
                a.remove(b"XFA");
            });
        }
    }
    add_fields(&mut doc, fresh_widgets, form_fonts);
    let n = kids.len() as i64;
    doc.objects.insert(tree, dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => n }.into());
    doc.catalog_mut().map_err(err)?.set("Pages", tree);
    doc.prune_objects();
    // Inserting pages from a protected file mustn't quietly unprotect them.
    let locked = base.filter(|b| b.lock.is_some()).or_else(|| pages.iter().map(|p| &p.src).find(|s| s.lock.is_some()));
    match lock {
        Lock::Password(p) => protect_with(&mut doc, p)?,
        Lock::Keep if base.is_some() && let Some(src) = locked => protect(&mut doc, src)?,
        _ => {}
    }
    let mut out = Vec::new();
    if base.is_some() { doc.save_modern(&mut out) } else { doc.save_to(&mut out) }.map_err(|e| e.to_string())?;
    Ok(out)
}

fn widgets(doc: &Document, page: ObjectId) -> Vec<ObjectId> {
    let Ok(p) = doc.get_dictionary(page) else { return vec![] };
    let Some(Object::Array(a)) = get(doc, p, b"Annots") else { return vec![] };
    a.iter()
        .filter_map(|o| o.as_reference().ok())
        .filter(|id| {
            doc.get_dictionary(*id)
                .is_ok_and(|d| get(doc, d, b"Subtype").and_then(|o| o.as_name().ok()) == Some(b"Widget"))
        })
        .collect()
}

fn edit_acroform(doc: &mut Document, f: impl FnOnce(&mut Dictionary)) {
    let Ok(cat) = doc.catalog_mut() else { return };
    let id = match cat.get_mut(b"AcroForm") {
        Ok(Object::Dictionary(d)) => return f(d),
        Ok(Object::Reference(id)) => *id,
        _ => return,
    };
    if let Ok(d) = doc.get_dictionary_mut(id) {
        f(d);
    }
}

fn acroform_fields(doc: &Document) -> Vec<Object> {
    doc.catalog()
        .ok()
        .and_then(|c| get_dict(doc, c, b"AcroForm"))
        .and_then(|a| get(doc, a, b"Fields"))
        .and_then(|o| o.as_array().ok())
        .cloned()
        .unwrap_or_default()
}

/// Remove form fields that no longer have a place on any page, values included.
fn drop_fields(doc: &mut Document, gone: &HashSet<ObjectId>) {
    if gone.is_empty() {
        return;
    }
    fn keep(doc: &mut Document, id: ObjectId, gone: &HashSet<ObjectId>, seen: &mut HashSet<ObjectId>, depth: u32) -> bool {
        if gone.contains(&id) {
            return false;
        }
        // A damaged tree can loop back on itself.
        if !seen.insert(id) {
            return true;
        }
        let kids = match doc.get_dictionary(id).ok().and_then(|d| get(doc, d, b"Kids")) {
            Some(Object::Array(k)) if depth < 32 => k.clone(),
            _ => return true,
        };
        let n = kids.len();
        let left: Vec<Object> =
            kids.into_iter().filter(|k| k.as_reference().map_or(true, |k| keep(doc, k, gone, seen, depth + 1))).collect();
        let alive = !left.is_empty() || n == 0;
        if left.len() != n
            && let Ok(d) = doc.get_dictionary_mut(id)
        {
            d.set("Kids", left);
        }
        if !alive {
            doc.objects.insert(id, Object::Null);
        }
        alive
    }
    let fields = acroform_fields(doc);
    let mut seen = HashSet::new();
    let left: Vec<Object> =
        fields.into_iter().filter(|o| o.as_reference().map_or(true, |id| keep(doc, id, gone, &mut seen, 0))).collect();
    for id in gone {
        doc.objects.insert(*id, Object::Null);
    }
    edit_acroform(doc, |a| {
        a.set("Fields", left);
        a.remove(b"XFA");
    });
}

/// Register form fields that arrived with inserted pages.
fn add_fields(doc: &mut Document, widgets: Vec<Object>, fonts: Dictionary) {
    if widgets.is_empty() {
        return;
    }
    let mut seen = HashSet::new();
    let mut fields = acroform_fields(doc);
    let title = |doc: &Document, id: ObjectId| doc.get_dictionary(id).ok().and_then(|d| get(doc, d, b"T")).and_then(|o| lopdf::decode_text_string(o).ok());
    let mut names: HashSet<String> = fields.iter().filter_map(|o| title(doc, o.as_reference().ok()?)).collect();
    for w in widgets {
        let Ok(mut id) = w.as_reference() else { continue };
        for _ in 0..32 {
            match doc.get_dictionary(id).ok().and_then(|d| d.get(b"Parent").ok()).and_then(|o| o.as_reference().ok()) {
                Some(p) if doc.get_dictionary(p).is_ok() => id = p,
                _ => break,
            }
        }
        if seen.insert(id) {
            // Boxes with the same name fill in together; a copied page should be independent.
            if let Some(t) = title(doc, id) {
                let mut new = t.clone();
                let mut n = 2;
                while !names.insert(new.clone()) {
                    new = format!("{t}_{n}");
                    n += 1;
                }
                if new != t && let Ok(d) = doc.get_dictionary_mut(id) {
                    d.set("T", text_string(&new));
                }
            }
            fields.push(Object::Reference(id));
        }
    }
    if doc.catalog().is_ok_and(|c| !c.has(b"AcroForm")) {
        let helv = doc.add_object(std_font_dict(StdFont::SANS));
        let af = doc.add_object(dictionary! {
            "Fields" => Object::Array(vec![]), "DA" => Object::string_literal("/Helv 0 Tf 0 g"),
            "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv } },
        });
        if let Ok(c) = doc.catalog_mut() {
            c.set("AcroForm", af);
        }
    }
    let mut dr = doc.catalog().ok().and_then(|c| get_dict(doc, c, b"AcroForm")).and_then(|a| get_dict(doc, a, b"DR")).cloned().unwrap_or_default();
    let mut have = get_dict(doc, &dr, b"Font").cloned().unwrap_or_default();
    for (k, v) in fonts.iter() {
        if !have.has(k) {
            have.set(k.clone(), v.clone());
        }
    }
    dr.set("Font", have);
    edit_acroform(doc, |a| {
        a.set("DR", dr);
        a.set("Fields", fields);
    });
}

fn write_page(doc: &mut Document, pid: ObjectId, ps: &PageState, map: &HashMap<ObjectId, ObjectId>) -> lopdf::Result<()> {
    let info = &ps.src.pages[ps.idx];
    let sdoc = &ps.src.doc;
    // Make inherited entries explicit, since the page tree is rebuilt flat.
    let page = sdoc.get_dictionary(info.id)?;
    let media = inherited(sdoc, page, b"MediaBox").and_then(|o| rect_of(sdoc, o)).unwrap_or(info.crop);
    let has_res = doc.get_dictionary(pid)?.has(b"Resources");
    if !has_res {
        // Resources came from a parent node: bring them across.
        let mut o = Object::Dictionary(info.res.clone());
        if !map.is_empty() || !doc.objects.contains_key(&info.id) || pid != info.id {
            let mut im = Importer::new(&ps.src);
            im.map = map.clone();
            let mut todo = vec![];
            im.remap(doc, &mut o, &mut todo);
            while let Some((old, new)) = todo.pop() {
                let mut o = sdoc.get_object(old).cloned().unwrap_or(Object::Null);
                im.remap(doc, &mut o, &mut todo);
                doc.objects.insert(new, o);
            }
        }
        doc.get_dictionary_mut(pid)?.set("Resources", o);
    }
    {
        let d = doc.get_dictionary_mut(pid)?;
        d.set("MediaBox", nums(&media));
        if info.crop != media {
            d.set("CropBox", nums(&info.crop));
        }
        d.set("Rotate", ps.total_rot() as i64);
    }
    for (w, v) in &ps.fields {
        let id = map.get(w).copied().unwrap_or(*w);
        set_field(doc, id, v)?;
    }
    if ps.objs.is_empty() && ps.edits.is_empty() {
        return Ok(());
    }

    let ops = ps.src.operations(ps.idx);
    let depth = |ops: &[Operation]| {
        let mut d = 0i32;
        for o in ops {
            match o.operator.as_str() {
                "q" => d += 1,
                "Q" => d = (d - 1).max(0),
                _ => {}
            }
        }
        d as usize
    };
    let closers = depth(&ops) + 1;
    let page_text = if ps.edits.is_empty() { None } else { Some(ps.src.text(ps.idx)) }
        .unwrap_or(PageText { lines: vec![], used: HashMap::new(), images: vec![] });
    let mut p = Painter::new(doc);
    let body: Option<Vec<u8>> = if ps.edits.is_empty() {
        None
    } else {
        let adv = text::advances(sdoc, &ops, Some(&info.res));
        let gone: HashSet<usize> = ps.edits.keys().filter_map(|l| page_text.lines.get(*l)).flat_map(|l| l.ops.iter().copied()).collect();
        let mut new = Vec::with_capacity(ops.len());
        for (i, o) in ops.into_iter().enumerate() {
            if !gone.contains(&i) {
                new.push(o);
                continue;
            }
            // Leave the pen where the removed text would have left it.
            match o.operator.as_str() {
                "'" => new.push(op("T*", vec![])),
                "\"" => {
                    new.push(op("Tw", o.operands.first().cloned().into_iter().collect()));
                    new.push(op("Tc", o.operands.get(1).cloned().into_iter().collect()));
                    new.push(op("T*", vec![]));
                }
                _ => {}
            }
            let a = adv.get(&i).copied().unwrap_or(0.0);
            new.push(op("TJ", vec![Object::Array(vec![real(-a)])]));
        }
        Some(Content { operations: new }.encode()?)
    };
    for (li, e) in &ps.edits {
        if let Some(l) = page_text.lines.get(*li) {
            p.edit(e, l, &page_text.used);
        }
    }
    for o in &ps.objs {
        p.obj(o, info.crop);
    }
    let Painter { ops, fonts, gstates, xobjects, .. } = p;

    let mut head = b"q\n".to_vec();
    let mut tail = b"\n".to_vec();
    tail.extend(b"Q ".repeat(closers));
    tail.push(b'\n');
    tail.extend(Content { operations: ops }.encode()?);
    tail.push(b'\n');
    let contents = if let Some(b) = body {
        head.extend(b);
        head.extend(tail);
        vec![doc.add_object(stream(Dictionary::new(), head)).into()]
    } else {
        // Content untouched: bracket the original streams.
        let mut mid: Vec<Object> = match doc.get_dictionary(pid)?.get(b"Contents") {
            Ok(o @ Object::Reference(_)) => match deref(doc, o) {
                Object::Array(a) => a.clone(),
                Object::Null => vec![],
                _ => vec![o.clone()],
            },
            Ok(Object::Array(a)) => a.clone(),
            _ => vec![],
        };
        mid.insert(0, doc.add_object(stream(Dictionary::new(), head)).into());
        mid.push(doc.add_object(stream(Dictionary::new(), tail)).into());
        mid
    };
    let mut res = get_dict(doc, doc.get_dictionary(pid)?, b"Resources").cloned().unwrap_or_default();
    for (k, add) in [(&b"Font"[..], fonts), (b"ExtGState", gstates), (b"XObject", xobjects)] {
        if !add.is_empty() {
            let mut d = get_dict(doc, &res, k).cloned().unwrap_or_default();
            d.extend(&add);
            for (name, v) in add.iter() {
                d.set(name.clone(), v.clone());
            }
            res.set(k.to_vec(), d);
        }
    }
    let d = doc.get_dictionary_mut(pid)?;
    d.set("Resources", res);
    d.set("Contents", contents);
    d.remove(b"Thumb");
    Ok(())
}

/// Whether a form box touches a redaction.
fn covered(doc: &Document, widget: ObjectId, ps: &PageState) -> bool {
    let Some(r) = doc.get_dictionary(widget).ok().and_then(|d| get(doc, d, b"Rect")).and_then(|o| rect_of(doc, o)) else { return true };
    ps.objs.iter().filter(|o| matches!(o.kind, Kind::Redact)).any(|o| {
        let b = view_to_user(ps.crop(), o.rot).bbox(o.rect.map(|v| v as f64));
        b[0] < r[2] && r[0] < b[2] && b[1] < r[3] && r[1] < b[3]
    })
}

/// A page with redactions becomes a picture of itself, so nothing under a black box remains.
fn flattened(doc: &mut Document, ps: &PageState) -> Result<Dictionary, String> {
    let mut bytes = export_inner(None, std::slice::from_ref(ps), false, &Lock::Keep)?;
    // Form boxes that stay fillable mustn't also be part of the picture.
    let mut alone = Document::load_mem(&bytes).map_err(|e| e.to_string())?;
    let first = alone.page_iter().next();
    if let Some(pid) = first {
        let hide: HashSet<ObjectId> = widgets(&alone, pid).into_iter().filter(|w| !covered(&alone, *w, ps)).collect();
        for w in hide {
            if let Ok(d) = alone.get_dictionary_mut(w) {
                d.set("F", 2);
                d.remove(b"AP");
            }
        }
        bytes.clear();
        alone.save_to(&mut bytes).map_err(|e| e.to_string())?;
    }
    let pdf = Pdf::new(bytes).map_err(|e| format!("{e:?}"))?;
    let (w, h, px) = draw(&pdf, 0, 200.0 / 72.0).ok_or("The redacted page couldn't be drawn, so nothing was saved.")?;
    let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|c| [c[0], c[1], c[2]]).collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
        .encode(&rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    let im = add_picture(doc, &Picture { w: w as u32, h: h as u32, rgba: vec![], jpeg: Some(jpeg) });
    // Same coordinates and rotation as before, so the form boxes still line up.
    let (vw, vh) = ps.size();
    let m = M([vw, 0.0, 0.0, -vh, 0.0, vh]).then(ps.to_user()).0;
    let c = format!("q {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} cm /Im0 Do Q", m[0], m[1], m[2], m[3], m[4], m[5]);
    let c = doc.add_object(stream(Dictionary::new(), c.into_bytes()));
    Ok(dictionary! {
        "Type" => "Page", "MediaBox" => nums(&ps.crop()), "Rotate" => ps.total_rot() as i64, "Contents" => c,
        "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => im } },
    })
}

fn set_field(doc: &mut Document, widget: ObjectId, value: &str) -> lopdf::Result<()> {
    let d = doc.get_dictionary(widget)?.clone();
    let ft = inherited(doc, &d, b"FT").and_then(|o| o.as_name().ok()).unwrap_or(b"").to_vec();
    // The value lives where the field type was declared: on the widget or an ancestor.
    let mut holder = widget;
    let mut cur = d.clone();
    for _ in 0..64 {
        if cur.has(b"FT") {
            break;
        }
        let Ok(p) = cur.get(b"Parent").and_then(|o| o.as_reference()) else { break };
        holder = p;
        cur = doc.get_dictionary(p)?.clone();
    }
    if ft == b"Btn" {
        let name = Object::Name(value.as_bytes().to_vec());
        doc.get_dictionary_mut(widget)?.set("AS", name.clone());
        let ff = inherited(doc, &d, b"Ff").map_or(0.0, num) as i64;
        // Turning one radio button off must not clear the one just turned on.
        if value != "Off" || ff & (1 << 15) == 0 {
            doc.get_dictionary_mut(holder)?.set("V", name);
        }
        return Ok(());
    }
    let rect = get(doc, &d, b"Rect").and_then(|o| rect_of(doc, o)).unwrap_or([0.0, 0.0, 100.0, 20.0]);
    let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
    let form_da = doc.catalog().ok().and_then(|c| get_dict(doc, c, b"AcroForm")).and_then(|a| get(doc, a, b"DA"));
    let da = inherited(doc, &d, b"DA").or(form_da).and_then(|o| o.as_str().ok()).unwrap_or(b"").to_vec();
    let da = Content::decode(&da).map(|c| c.operations).unwrap_or_default();
    let mut size = da.iter().find(|o| o.operator == "Tf").and_then(|o| o.operands.get(1)).map_or(0.0, num);
    let color = da.iter().rfind(|o| matches!(o.operator.as_str(), "g" | "rg" | "k")).cloned();
    let ff = inherited(doc, &d, b"Ff").map_or(0.0, num) as i64;
    let multi = ft == b"Tx" && ff & (1 << 12) != 0;
    let quad = inherited(doc, &d, b"Q").map_or(0.0, num) as i64;
    let font = StdFont::SANS;
    if size <= 0.0 {
        size = if multi { 11.0 } else { (h * 0.68).clamp(4.0, 12.0) };
        let tw = font.width(&encodable(value));
        if !multi && tw * size > w - 4.0 {
            size = ((w - 4.0) / tw).max(4.0);
        }
    }
    let mut lines: Vec<String> = Vec::new();
    for para in value.split('\n') {
        let mut l = String::new();
        for word in para.split(' ') {
            let t = if l.is_empty() { word.to_string() } else { format!("{l} {word}") };
            if multi && !l.is_empty() && font.width(&encodable(&t)) * size > w - 6.0 {
                lines.push(std::mem::replace(&mut l, word.to_string()));
            } else {
                l = t;
            }
        }
        lines.push(l);
    }
    if !multi {
        lines = vec![lines.join(" ")];
    }
    let mut ops = Vec::new();
    let mk = get_dict(doc, &d, b"MK").cloned().unwrap_or_default();
    for (k, border) in [(&b"BG"[..], false), (b"BC", true)] {
        let Some(Object::Array(c)) = get(doc, &mk, k) else { continue };
        let name = match (c.len(), border) {
            (1, false) => "g",
            (3, false) => "rg",
            (4, false) => "k",
            (1, true) => "G",
            (3, true) => "RG",
            (4, true) => "K",
            _ => continue,
        };
        ops.push(op(name, c.clone()));
        let i = if border { 0.5 } else { 0.0 };
        ops.push(op("re", nums(&[i, i, w - 2.0 * i, h - 2.0 * i])));
        ops.push(op(if border { "S" } else { "f" }, vec![]));
    }
    ops.push(op("BMC", vec!["Tx".into()]));
    ops.push(op("q", vec![]));
    ops.push(op("re", nums(&[1.0, 1.0, w - 2.0, h - 2.0])));
    ops.push(op("W", vec![]));
    ops.push(op("n", vec![]));
    ops.push(op("BT", vec![]));
    ops.push(color.unwrap_or_else(|| op("g", vec![0.into()])));
    ops.push(op("Tf", vec!["Helv".into(), real(size)]));
    for (i, l) in lines.iter().enumerate() {
        let tw = font.width(&encodable(l)) * size;
        let x = match quad {
            1 => (w - tw) / 2.0,
            2 => w - tw - 2.0,
            _ => 2.0,
        };
        let y = if multi { h - 3.0 - size * (0.9 + 1.15 * i as f64) } else { (h - size) / 2.0 + size * 0.22 };
        ops.push(op("Tm", nums(&[1.0, 0.0, 0.0, 1.0, x, y])));
        ops.push(op("Tj", vec![win_string(l)]));
    }
    ops.push(op("ET", vec![]));
    ops.push(op("Q", vec![]));
    ops.push(op("EMC", vec![]));
    let helv = doc.add_object(std_font_dict(font));
    let ap = doc.add_object(stream(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => nums(&[0.0, 0.0, w, h]),
            "Resources" => dictionary! { "Font" => dictionary! { "Helv" => helv } },
        },
        Content { operations: ops }.encode()?,
    ));
    doc.get_dictionary_mut(widget)?.set("AP", dictionary! { "N" => ap });
    let h = doc.get_dictionary_mut(holder)?;
    h.set("V", text_string(value));
    h.remove(b"RV");
    h.remove(b"I");
    Ok(())
}

pub fn load_picture(bytes: Vec<u8>) -> Result<Picture, String> {
    use image::ImageDecoder;
    let r = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    let is_jpeg = r.format() == Some(image::ImageFormat::Jpeg);
    let mut dec = r.into_decoder().map_err(|_| "Only PNG and JPEG pictures can be added.".to_string())?;
    let (w, h) = dec.dimensions();
    if w as u64 * h as u64 > 100_000_000 {
        return Err("That picture is too large to add (over 100 megapixels).".into());
    }
    let orient = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let plain = dec.color_type() == image::ColorType::Rgb8 && orient == image::metadata::Orientation::NoTransforms;
    // CMYK JPEGs also decode as RGB; their raw bytes can't be used as DeviceRGB.
    let three = is_jpeg && jpeg_components(&bytes) == Some(3);
    let mut im = image::DynamicImage::from_decoder(dec).map_err(|e| e.to_string())?;
    im.apply_orientation(orient);
    if im.width().max(im.height()) > 4000 {
        im = im.resize(4000, 4000, image::imageops::FilterType::Triangle);
        let im = im.to_rgba8();
        return Ok(Picture { w: im.width(), h: im.height(), rgba: im.into_raw(), jpeg: None });
    }
    let im = im.to_rgba8();
    Ok(Picture { w: im.width(), h: im.height(), rgba: im.into_raw(), jpeg: (plain && three).then_some(bytes) })
}

fn jpeg_components(b: &[u8]) -> Option<u8> {
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xff {
            return None;
        }
        let m = b[i + 1];
        if (0xc0..=0xcf).contains(&m) && ![0xc4, 0xc8, 0xcc].contains(&m) {
            return Some(b[i + 9]);
        }
        i += 2 + ((b[i + 2] as usize) << 8 | b[i + 3] as usize);
    }
    None
}

pub type FieldValues = BTreeMap<ObjectId, String>;
