//! Saving as other kinds of file: Word, web page, plain text and pictures.
//!
//! A PDF only says where letters sit, not what is a paragraph or a table, so the page is
//! first turned back into blocks from the positions of its lines.
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Arc;

use crate::engine::{self, Field, FieldKind, Picture8, Source};
use crate::model::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Word,
    Text,
    Web,
    Png,
    Jpeg,
}

impl Format {
    pub const ALL: [(Format, &'static str, &'static str); 5] = [
        (Format::Word, "Word document (.docx)", "docx"),
        (Format::Text, "Plain text (.txt)", "txt"),
        (Format::Web, "Web page (.html)", "html"),
        (Format::Png, "PNG pictures", "png"),
        (Format::Jpeg, "JPEG pictures", "jpg"),
    ];
    pub fn picture(self) -> bool {
        matches!(self, Format::Png | Format::Jpeg)
    }
}

/// A fillable box, with its current value.
struct Fill {
    field: Field,
    value: String,
    width: f64,
}

impl Fill {
    fn on(&self) -> bool {
        self.value == self.field.on
    }
    fn is_box(&self) -> bool {
        matches!(self.field.kind, FieldKind::Check | FieldKind::Radio)
    }
}

#[derive(Clone)]
struct Span {
    fill: Option<Arc<Fill>>,
    text: String,
    font: String,
    family: Family,
    bold: bool,
    italic: bool,
    size: f64,
    color: [u8; 3],
}

/// One line, or one cell where a row has wide gaps.
#[derive(Clone)]
struct Seg {
    x0: f64,
    x1: f64,
    /// Baseline, from the top of the page.
    y: f64,
    size: f64,
    spans: Vec<Span>,
}

enum Block {
    Para { spans: Vec<Span>, tabs: Vec<f64>, indent: f64, center: bool, gap: f64, pitch: f64 },
    Image { jpeg: Vec<u8>, w: f64, h: f64, indent: f64, gap: f64 },
}

struct Page {
    w: f64,
    h: f64,
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
    blocks: Vec<Block>,
}

/// File contents for the document formats.
pub fn document(pages: &[PageState], f: Format) -> Result<Vec<u8>, String> {
    // Going through the engine applies edits, form entries and redactions first.
    let src = engine::settled(pages, true)?;
    let pages: Vec<Page> = (0..src.pages.len()).map(|i| read_page(&src, i, f != Format::Text, fills(&pages[i]))).collect();
    if f == Format::Text && pages.iter().all(|p| p.blocks.is_empty()) {
        return Err("There is no text in these pages. They may be scans or pictures.".into());
    }
    Ok(match f {
        Format::Word => docx(&pages)?,
        Format::Web => html(&pages).into_bytes(),
        _ => text(&pages).into_bytes(),
    })
}

/// One page as a picture, at 200 dots per inch.
pub fn picture(page: &PageState, f: Format) -> Result<Vec<u8>, String> {
    let src = engine::settled(std::slice::from_ref(page), false)?;
    let p = draw(&src, 0, 200.0 / 72.0)?;
    if f == Format::Jpeg {
        return jpeg(&p, [0, 0, p.0, p.1], 88);
    }
    let rgb = crop(&p, [0, 0, p.0, p.1]);
    let gray = rgb.chunks_exact(3).all(|c| c[0] == c[1] && c[1] == c[2]);
    let mut out = Vec::new();
    let enc = image::codecs::png::PngEncoder::new_with_quality(
        &mut out,
        image::codecs::png::CompressionType::Best,
        image::codecs::png::FilterType::Adaptive,
    );
    use image::ImageEncoder;
    // Black-and-white pages take a third of the space without color.
    let (data, kind) = if gray {
        (rgb.chunks_exact(3).map(|c| c[0]).collect(), image::ExtendedColorType::L8)
    } else {
        (rgb, image::ExtendedColorType::Rgb8)
    };
    enc.write_image(&data, p.0 as u32, p.1 as u32, kind).map_err(|e| e.to_string())?;
    Ok(out)
}

/// A page of a settled document as raw pixels, `scale` per point.
pub fn draw(src: &Arc<Source>, idx: usize, scale: f32) -> Result<Picture8, String> {
    let p = PageState {
        uid: 0,
        src: src.clone(),
        idx,
        rot: 0,
        objs: vec![],
        edits: Default::default(),
        fields: Default::default(),
        rev: 0,
    };
    engine::render_page(&p, scale).ok_or_else(|| format!("Page {} couldn't be drawn.", idx + 1))
}

fn crop(p: &Picture8, r: [usize; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity((r[2] - r[0]) * (r[3] - r[1]) * 3);
    for y in r[1]..r[3] {
        for x in r[0]..r[2] {
            let i = (y * p.0 + x) * 4;
            out.extend_from_slice(&p.2[i..i + 3]);
        }
    }
    out
}

fn jpeg(p: &Picture8, r: [usize; 4], quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode(&crop(p, r), (r[2] - r[0]) as u32, (r[3] - r[1]) as u32, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

// ---- from positions back to structure ------------------------------------------------

/// The font's everyday name if it's one Word knows, else a close match.
fn font_name(raw: &str, f: Family) -> String {
    let n: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
    for k in [
        "Calibri", "Cambria", "Georgia", "Verdana", "Tahoma", "Trebuchet MS", "Garamond", "Consolas", "Segoe UI",
        "Century Gothic", "Aptos", "Candara", "Constantia", "Corbel", "Book Antiqua", "Comic Sans MS",
    ] {
        if n.starts_with(&k.to_lowercase().replace(' ', "")) {
            return k.into();
        }
    }
    match f {
        Family::Sans => "Arial",
        Family::Serif => "Times New Roman",
        Family::Mono => "Courier New",
    }
    .into()
}

/// Form boxes of a page with where they sit on it, in view space.
fn fills(p: &PageState) -> Vec<([f64; 4], Fill)> {
    let inv = p.to_user().inv();
    let redactions: Vec<[f64; 4]> =
        p.objs.iter().filter(|o| matches!(o.kind, Kind::Redact)).map(|o| view_to_user(p.crop(), o.rot).then(inv).bbox(o.rect.map(|v| v as f64))).collect();
    p.src
        .fields(p.idx)
        .into_iter()
        .map(|field| {
            let r = inv.bbox(field.rect);
            let value = p.fields.get(&field.widget).unwrap_or(&field.value).clone();
            (r, Fill { value, width: r[2] - r[0], field })
        })
        .filter(|(r, _)| !redactions.iter().any(|b| b[0] < r[2] && r[0] < b[2] && b[1] < r[3] && r[1] < b[3]))
        .collect()
}

fn read_page(src: &Arc<Source>, idx: usize, pictures: bool, fills: Vec<([f64; 4], Fill)>) -> Page {
    let info = &src.pages[idx];
    let (w, h) = view_size(info.crop, info.rot);
    let to_view = view_to_user(info.crop, info.rot).inv();
    let t = src.text(idx);
    let mut segs = Vec::new();
    let mut slanted = Vec::new();
    for l in &t.lines {
        let m = l.m.then(to_view);
        let em = m.0[2].hypot(m.0[3]);
        let (x, y) = m.at(0.0, 0.0);
        if !(em > 0.5 && x.is_finite() && y.is_finite()) || x < -5.0 || y < -5.0 || x > w + 5.0 || y > h + em {
            continue;
        }
        let k = m.0[0].hypot(m.0[1]);
        let level = m.0[1].abs() < 0.02 * k && m.0[0] > 0.0;
        let out = if level { &mut segs } else { &mut slanted };
        let mut cur: Option<Seg> = None;
        let chars: Vec<char> = l.text.chars().collect();
        for g in &l.glyphs {
            let gap = g.code.is_none() && g.x1 - g.x0 > 1.0;
            if gap {
                out.extend(cur.take());
                continue;
            }
            let p = &l.pieces[g.piece];
            let std = p.font.std;
            let span = Span {
                fill: None,
                text: chars[g.at..(g.at + g.len).min(chars.len())].iter().filter(|c| **c != '\u{fffd}').collect(),
                font: font_name(&p.font.name, std.family),
                family: std.family,
                bold: std.bold,
                italic: std.italic,
                size: (em * p.k * 2.0).round() / 2.0,
                color: p.color.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8),
            };
            let s = cur.get_or_insert(Seg { x0: x + g.x0 * k, x1: 0.0, y, size: em, spans: vec![] });
            s.x1 = x + g.x1 * k;
            push(&mut s.spans, span);
        }
        out.extend(cur);
    }
    segs.retain(|s| s.spans.iter().any(|s| !s.text.trim().is_empty()));
    for (r, f) in fills {
        let tall_by = r[3] - r[1];
        if r[2] < 0.0 || r[3] < 0.0 || r[0] > w || r[1] > h {
            continue;
        }
        let tall = f.field.kind == FieldKind::Text { multiline: true };
        let size = if tall { 10.0 } else { (tall_by * 0.6).clamp(7.0, 12.0) };
        let guess = if tall { r[1] + size * 1.2 } else { r[3] - tall_by * 0.28 };
        // Sit on the same line as a label beside the box.
        let y = segs.iter().filter(|s| s.y > r[1] && s.y < r[3] + 4.0 && s.spans.iter().all(|s| s.fill.is_none())).map(|s| s.y).min_by(|a, b| (a - guess).abs().total_cmp(&(b - guess).abs())).unwrap_or(guess);
        let text = match (f.is_box(), f.on()) {
            (true, true) => "[x]".into(),
            (true, false) => "[ ]".into(),
            _ => f.value.clone(),
        };
        let span = Span { text, fill: Some(Arc::new(f)), font: "Arial".into(), family: Family::Sans, bold: false, italic: false, size: (size * 2.0).round() / 2.0, color: [0; 3] };
        segs.push(Seg { x0: r[0], x1: r[2], y, size, spans: vec![span] });
    }

    // Pictures on the page. A full-page one behind text is a background or a scan with
    // recognized text; without text it is the page.
    let mut boxes: Vec<[f64; 4]> = Vec::new();
    if pictures {
        for b in &t.images {
            let b = to_view.bbox(*b);
            let b = [b[0].max(0.0), b[1].max(0.0), b[2].min(w), b[3].min(h)];
            let area = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
            if b[2] - b[0] < 12.0 || b[3] - b[1] < 12.0 || (area > 0.8 * w * h && !segs.is_empty()) {
                continue;
            }
            boxes.push(b);
        }
        // Some programs slice pictures into strips; put them back together.
        let mut i = 0;
        while i < boxes.len() {
            let a = boxes[i];
            let hit = (i + 1..boxes.len()).find(|j| {
                let b = boxes[*j];
                a[0] <= b[2] + 1.0 && b[0] <= a[2] + 1.0 && a[1] <= b[3] + 1.0 && b[1] <= a[3] + 1.0
            });
            match hit {
                Some(j) => {
                    let b = boxes.swap_remove(j);
                    boxes[i] = [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])];
                    i = 0;
                }
                None => i += 1,
            }
        }
        boxes.truncate(60);
        if boxes.is_empty() && segs.is_empty() && !slanted.is_empty() {
            boxes.push([0.0, 0.0, w, h]);
            slanted.clear();
        }
    }

    let mut order = Vec::new();
    cut(segs, w, 0, &mut order);
    order.extend(slanted.into_iter().map(|s| vec![s]));

    let left = order.iter().flatten().map(|s| s.x0).chain(boxes.iter().map(|b| b[0])).fold(w, f64::min).clamp(0.0, w * 0.4);
    let right_edge = order.iter().flatten().map(|s| s.x1).chain(boxes.iter().map(|b| b[2])).fold(0.0, f64::max).max(w * 0.6).min(w);
    let top = order.iter().flatten().map(|s| s.y - s.size).chain(boxes.iter().map(|b| b[1])).fold(h, f64::min).clamp(0.0, h * 0.5);
    let bottom = order.iter().flatten().map(|s| s.y + s.size * 0.3).chain(boxes.iter().map(|b| b[3])).fold(0.0, f64::max).min(h);

    // Text into paragraphs, remembering where each starts so pictures can go in between.
    let mut placed: Vec<(f64, Block)> = Vec::new();
    let mut pen = top;
    let mut i = 0;
    while i < order.len() {
        let row = &order[i];
        let s = &row[0];
        let (y, size) = (s.y, row.iter().map(|s| s.size).fold(0.0, f64::max));
        let mut spans = s.spans.clone();
        let mut tabs = Vec::new();
        for c in &row[1..] {
            tabs.push(c.x0 - left);
            let tab = Span { text: "\t".into(), fill: None, ..spans.last().unwrap().clone() };
            push(&mut spans, tab);
            for x in &c.spans {
                push(&mut spans, x.clone());
            }
        }
        let mut last = y;
        let mut pitch = size * 1.17;
        let mut n = 1;
        let mut j = i + 1;
        let has_fill = |r: &[Seg]| r.iter().any(|s| s.spans.iter().any(|s| s.fill.is_some()));
        if row.len() == 1 && !has_fill(row) {
            // Right edge of the text around here, to tell a wrapped line from a short one.
            let near = |r: &Vec<Seg>| r.len() == 1 && (r[0].size / size - 1.0).abs() < 0.08 && r[0].x0 < s.x1 && r[0].x1 > s.x0;
            let edge = order[i..(i + 12).min(order.len())].iter().filter(|r| near(r)).map(|r| r[0].x1).fold(0.0, f64::max);
            let mut prev = s;
            while let Some([c]) = order.get(j).map(|r| r.as_slice()) {
                let step = c.y - last;
                let wrapped = edge - prev.x1 < size * 6.0 && prev.x1 - prev.x0 > size * 12.0;
                let aligned = (c.x0 - prev.x0).abs() < 3.0 || (n == 1 && c.x0 < s.x0 && s.x0 - c.x0 < size * 4.0) || (n == 1 && bullet(&s.spans) && c.x0 > s.x0 && c.x0 - s.x0 < size * 4.0);
                let same = (c.size / size - 1.0).abs() < 0.08 && c.spans[0].bold == prev.spans.last().unwrap().bold;
                let close = step > size * 0.6 && step < size * 1.9 && (n == 1 || (step - pitch).abs() < size * 0.25);
                if !(wrapped && aligned && same && close) || bullet(&c.spans) || c.spans[0].fill.is_some() {
                    break;
                }
                join(&mut spans, &c.spans);
                (pitch, last, prev) = (step, c.y, c);
                n += 1;
                j += 1;
            }
        }
        let mid = (s.x0 + s.x1) / 2.0;
        let center = n == 1 && row.len() == 1 && (mid - (left + right_edge) / 2.0).abs() < 6.0 && s.x0 - left > 20.0;
        let start = y - pitch * 0.8;
        let gap = (start - pen).clamp(0.0, 200.0);
        pen = last + pitch * 0.2;
        placed.push((y, Block::Para { spans, tabs, indent: (s.x0 - left).max(0.0), center, gap, pitch }));
        i = j;
    }
    boxes.sort_by(|a, b| a[1].total_cmp(&b[1]));
    if !boxes.is_empty() {
        const S: f64 = 150.0 / 72.0;
        if let Ok(p) = draw(src, idx, S as f32) {
            for b in boxes {
                let px = |v: f64, max: usize| ((v * S).round().max(0.0) as usize).min(max);
                let r = [px(b[0], p.0), px(b[1], p.1), px(b[2], p.0), px(b[3], p.1)];
                if r[2] <= r[0] || r[3] <= r[1] {
                    continue;
                }
                if let Ok(jpeg) = jpeg(&p, r, 82) {
                    let at = placed.iter().position(|x| x.0 > b[1]).unwrap_or(placed.len());
                    let im = Block::Image { jpeg, w: b[2] - b[0], h: b[3] - b[1], indent: (b[0] - left).max(0.0), gap: 4.0 };
                    // The space the picture takes was counted as a gap before the next paragraph.
                    if let Some((_, Block::Para { gap, .. })) = placed.get_mut(at) {
                        *gap = (*gap - (b[3] - b[1])).max(0.0);
                    }
                    placed.insert(at, (b[1], im));
                }
            }
        }
    }
    Page { w, h, left, right: w - right_edge, top, bottom: h - bottom, blocks: placed.into_iter().map(|x| x.1).collect() }
}

fn push(v: &mut Vec<Span>, s: Span) {
    if let Some(l) = v.last_mut().filter(|l| l.fill.is_none() && s.fill.is_none()) {
        // Spaces take whatever look surrounds them.
        let same = l.font == s.font && l.bold == s.bold && l.italic == s.italic && l.size == s.size && l.color == s.color;
        if same || s.text.trim().is_empty() {
            l.text.push_str(&s.text);
            return;
        }
    }
    v.push(s);
}

fn join(to: &mut Vec<Span>, next: &[Span]) {
    let lower = next[0].text.chars().next().is_some_and(|c| c.is_lowercase());
    let l = &mut to.last_mut().unwrap().text;
    let hyphen = l.ends_with('-') && l.chars().rev().nth(1).is_some_and(|c| c.is_alphabetic());
    if hyphen && lower {
        l.pop();
    } else if !l.ends_with(' ') {
        l.push(' ');
    }
    for s in next {
        push(to, s.clone());
    }
}

fn bullet(s: &[Span]) -> bool {
    let t: String = s.iter().flat_map(|s| s.text.chars()).take(6).collect();
    let t = t.trim_start();
    let Some(c) = t.chars().next() else { return false };
    if "•◦▪■●○‣⁃–*-".contains(c) {
        return t.chars().nth(1).is_none_or(|c| c == ' ');
    }
    let word = t.split(' ').next().unwrap_or("");
    word.len() <= 4 && word.ends_with(['.', ')']) && word[..word.len() - 1].chars().all(|c| c.is_ascii_digit()) && word.len() > 1
}

/// Reading order: split into columns where a clear gutter runs down the page, otherwise
/// at the widest horizontal gap, and so on inside each part. Ends in rows of cells.
fn cut(mut segs: Vec<Seg>, w: f64, depth: u32, out: &mut Vec<Vec<Seg>>) {
    if segs.len() > 5 && depth < 40 {
        segs.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let mut edge = segs[0].x1;
        let mut best: Option<(usize, f64)> = None;
        for i in 1..segs.len() {
            let gap = segs[i].x0 - edge;
            if gap > 7.0 && best.is_none_or(|b| gap > b.1) {
                best = Some((i, gap));
            }
            edge = edge.max(segs[i].x1);
        }
        // Columns of prose are wide; narrow ones side by side are a table, read across.
        let wide = |s: &[Seg]| s.iter().filter(|s| s.x1 - s.x0 > w * 0.24 && s.spans[0].fill.is_none()).count();
        if let Some((i, _)) = best.filter(|b| {
            let (l, r) = (wide(&segs[..b.0]), wide(&segs[b.0..]));
            l >= 2 && r >= 2 && l + r >= 5
        }) {
            let r = segs.split_off(i);
            cut(segs, w, depth + 1, out);
            return cut(r, w, depth + 1, out);
        }
        segs.sort_by(|a, b| a.y.total_cmp(&b.y));
        let gap = |i: usize| (segs[i].y - segs[i].size) - segs[i - 1].y;
        let at = (1..segs.len()).max_by(|a, b| gap(*a).total_cmp(&gap(*b))).unwrap();
        if gap(at) > segs[at].size * 0.6 {
            let r = segs.split_off(at);
            cut(segs, w, depth + 1, out);
            return cut(r, w, depth + 1, out);
        }
    }
    segs.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut rows: Vec<Vec<Seg>> = Vec::new();
    for s in segs {
        match rows.last_mut() {
            Some(r) if (s.y - r[0].y).abs() < 0.35 * s.size.min(r[0].size) => r.push(s),
            _ => rows.push(vec![s]),
        }
    }
    for mut r in rows {
        r.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        out.push(r);
    }
}

// ---- writing -------------------------------------------------------------------------

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            // Not allowed in XML at all.
            c if (c < ' ' && c != '\t' && c != '\n') || c == '\u{fffe}' || c == '\u{ffff}' => {}
            c => o.push(c),
        }
    }
    o
}

fn text(pages: &[Page]) -> String {
    let mut o = String::from('\u{feff}');
    for (i, p) in pages.iter().enumerate() {
        if i > 0 {
            o.push_str("\r\n\r\n");
        }
        for b in &p.blocks {
            if let Block::Para { spans, gap, pitch, .. } = b {
                if *gap > pitch * 0.5 && !o.ends_with("\r\n\r\n") && o.len() > 3 {
                    o.push_str("\r\n");
                }
                spans.iter().for_each(|s| o.push_str(&s.text));
                o.truncate(o.trim_end_matches(' ').len());
                o.push_str("\r\n");
            }
        }
    }
    o
}

fn html(pages: &[Page]) -> String {
    let mut o = String::from(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><title>Document</title>\n\
         <style>body{margin:0;background:#e4e6e7}section{background:#fff;margin:16px auto;box-sizing:border-box;max-width:100%}p{margin:0;white-space:pre-wrap;position:relative}input,select,textarea{box-sizing:border-box;border:1px solid #8aa;background:#eef4ff;font-family:sans-serif;vertical-align:baseline}img{display:block;max-width:100%}</style></head><body>\n",
    );
    for p in pages {
        let _ = writeln!(o, "<section style=\"width:{:.0}pt;min-height:{:.0}pt;padding:{:.0}pt {:.0}pt {:.0}pt {:.0}pt\">", p.w, p.h, p.top, p.right * 0.8, p.bottom, p.left);
        for b in &p.blocks {
            match b {
                Block::Para { spans, indent, center, gap, pitch, tabs } => {
                    let _ = write!(o, "<p style=\"margin-top:{gap:.0}pt;line-height:{pitch:.1}pt;");
                    o.push_str(&if *center { "text-align:center".into() } else { format!("margin-left:{indent:.0}pt") });
                    o.push_str("\">");
                    // Cells sit at their own distance from the left, as tab stops do in Word.
                    let mut stops = tabs.iter();
                    let mut open = false;
                    for s in spans {
                        if s.text == "\t" && s.fill.is_none() {
                            if std::mem::replace(&mut open, true) {
                                o.push_str("</span>");
                            }
                            let _ = write!(o, "<span style=\"position:absolute;left:{:.0}pt\">", stops.next().unwrap_or(&0.0) - indent);
                            continue;
                        }
                        if let Some(f) = &s.fill {
                            html_fill(&mut o, f, s.size);
                            continue;
                        }
                        let kind = match s.family {
                            Family::Sans => "sans-serif",
                            Family::Serif => "serif",
                            Family::Mono => "monospace",
                        };
                        let _ = write!(o, "<span style=\"font:{}{}{}pt '{}',{kind}", if s.italic { "italic " } else { "" }, if s.bold { "bold " } else { "" }, s.size, s.font);
                        if s.color != [0; 3] {
                            let _ = write!(o, ";color:#{:02x}{:02x}{:02x}", s.color[0], s.color[1], s.color[2]);
                        }
                        let _ = write!(o, ";line-height:inherit\">{}</span>", esc(&s.text));
                    }
                    o.push_str(if open { "</span></p>\n" } else { "</p>\n" });
                }
                Block::Image { jpeg, w, indent, gap, .. } => {
                    let _ = writeln!(o, "<img alt=\"\" style=\"width:{w:.0}pt;margin:{gap:.0}pt 0 0 {indent:.0}pt\" src=\"data:image/jpeg;base64,{}\">", base64(jpeg));
                }
            }
        }
        o.push_str("</section>\n");
    }
    o.push_str("</body></html>\n");
    o
}

fn html_fill(o: &mut String, f: &Fill, size: f64) {
    let name = esc(&f.field.name);
    let style = format!("style=\"width:{:.0}pt;font-size:{size}pt\"", f.width);
    let _ = match f.field.kind {
        FieldKind::Check => write!(o, "<input type=\"checkbox\" name=\"{name}\"{}>", if f.on() { " checked" } else { "" }),
        FieldKind::Radio => write!(o, "<input type=\"radio\" name=\"{name}\" value=\"{}\"{}>", esc(&f.field.on), if f.on() { " checked" } else { "" }),
        FieldKind::Text { multiline: true } => {
            write!(o, "<textarea name=\"{name}\" style=\"width:{:.0}pt;height:{:.0}pt;font-size:{size}pt\">{}</textarea>", f.width, f.field.rect[3] - f.field.rect[1], esc(&f.value))
        }
        FieldKind::Choice if !f.field.options.is_empty() => {
            let _ = write!(o, "<select name=\"{name}\" {style}>");
            for x in &f.field.options {
                let _ = write!(o, "<option{}>{}</option>", if *x == f.value { " selected" } else { "" }, esc(x));
            }
            write!(o, "</select>")
        }
        _ => write!(o, "<input name=\"{name}\" value=\"{}\" {style}>", esc(&f.value)),
    };
}

/// A Word content control: the document stays an ordinary one, but the box can be filled in.
fn word_fill(o: &mut String, f: &Fill, size: f64) {
    let half = (size * 2.0).round() as i64;
    let _ = write!(o, "<w:sdt><w:sdtPr>");
    if !f.field.name.is_empty() {
        let n: String = f.field.name.chars().take(64).collect();
        let _ = write!(o, "<w:alias w:val=\"{}\"/>", esc(&n));
    }
    if f.is_box() {
        let on = f.on();
        let _ = write!(
            o,
            "<w14:checkbox><w14:checked w14:val=\"{}\"/><w14:checkedState w14:val=\"2612\" w14:font=\"MS Gothic\"/><w14:uncheckedState w14:val=\"2610\" w14:font=\"MS Gothic\"/></w14:checkbox></w:sdtPr><w:sdtContent><w:r><w:rPr><w:rFonts w:ascii=\"MS Gothic\" w:eastAsia=\"MS Gothic\" w:hAnsi=\"MS Gothic\" w:hint=\"eastAsia\"/><w:sz w:val=\"{half}\"/></w:rPr><w:t>{}</w:t></w:r></w:sdtContent></w:sdt>",
            on as u8,
            if on { "☒" } else { "☐" }
        );
        return;
    }
    let empty = f.value.trim().is_empty();
    if empty {
        o.push_str("<w:showingPlcHdr/>");
    }
    match f.field.kind {
        FieldKind::Choice if !f.field.options.is_empty() => {
            o.push_str("<w:comboBox>");
            let mut seen = std::collections::HashSet::new();
            for x in f.field.options.iter().filter(|x| !x.is_empty() && seen.insert(x.as_str())) {
                let _ = write!(o, "<w:listItem w:displayText=\"{0}\" w:value=\"{0}\"/>", esc(x));
            }
            o.push_str("</w:comboBox>");
        }
        FieldKind::Text { multiline: true } => o.push_str("<w:text w:multiLine=\"1\"/>"),
        _ => o.push_str("<w:text/>"),
    }
    let _ = write!(o, "</w:sdtPr><w:sdtContent><w:r><w:rPr><w:rFonts w:ascii=\"Arial\" w:hAnsi=\"Arial\" w:cs=\"Arial\"/>{}<w:sz w:val=\"{half}\"/></w:rPr>", if empty { "<w:color w:val=\"808080\"/>" } else { "" });
    let shown = if empty { if f.width > 70.0 { "Click to fill in" } else { "____" } } else { &f.value };
    for (i, l) in shown.split('\n').enumerate() {
        o.push_str(if i > 0 { "<w:br/>" } else { "" });
        let _ = write!(o, "<w:t xml:space=\"preserve\">{}</w:t>", esc(l));
    }
    o.push_str("</w:r></w:sdtContent></w:sdt>");
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            o.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    o
}

fn docx(pages: &[Page]) -> Result<Vec<u8>, String> {
    let tw = |v: f64| (v * 20.0).round() as i64;
    let mut body = String::new();
    let mut rels = String::new();
    let mut media = Vec::new();
    for (pi, p) in pages.iter().enumerate() {
        // Each page is its own section, so mixed sizes and orientations survive. Space at the
        // bottom is left free in case Word's fonts run slightly longer than the original's.
        let section = format!(
            "<w:sectPr><w:pgSz w:w=\"{}\" w:h=\"{}\"{}/><w:pgMar w:top=\"{}\" w:right=\"{}\" w:bottom=\"{}\" w:left=\"{}\" w:header=\"0\" w:footer=\"0\" w:gutter=\"0\"/></w:sectPr>",
            tw(p.w), tw(p.h), if p.w > p.h { " w:orient=\"landscape\"" } else { "" },
            tw(p.top), tw((p.right * 0.6).max(0.0)), tw((p.bottom * 0.25).min(18.0)), tw(p.left)
        );
        let last_page = pi + 1 == pages.len();
        for (bi, b) in p.blocks.iter().enumerate() {
            let sect = if !last_page && bi + 1 == p.blocks.len() { section.as_str() } else { "" };
            match b {
                Block::Para { spans, tabs, indent, center, gap, pitch } => {
                    body.push_str("<w:p><w:pPr>");
                    if !tabs.is_empty() {
                        body.push_str("<w:tabs>");
                        for t in tabs {
                            let _ = write!(body, "<w:tab w:val=\"left\" w:pos=\"{}\"/>", tw(*t));
                        }
                        body.push_str("</w:tabs>");
                    }
                    let _ = write!(body, "<w:spacing w:before=\"{}\" w:after=\"0\" w:line=\"{}\" w:lineRule=\"{}\"/>", tw(*gap), tw(*pitch).max(20), if spans.iter().any(|s| s.fill.is_some()) { "atLeast" } else { "exact" });
                    if *center {
                        body.push_str("<w:jc w:val=\"center\"/>");
                    } else if *indent > 0.5 {
                        let _ = write!(body, "<w:ind w:left=\"{}\"/>", tw(*indent));
                    }
                    let _ = write!(body, "{sect}</w:pPr>");
                    for s in spans {
                        if let Some(f) = &s.fill {
                            word_fill(&mut body, f, s.size);
                            continue;
                        }
                        let _ = write!(body, "<w:r><w:rPr><w:rFonts w:ascii=\"{0}\" w:hAnsi=\"{0}\" w:cs=\"{0}\"/>", s.font);
                        body.push_str(if s.bold { "<w:b/>" } else { "" });
                        body.push_str(if s.italic { "<w:i/>" } else { "" });
                        if s.color != [0; 3] {
                            let _ = write!(body, "<w:color w:val=\"{:02X}{:02X}{:02X}\"/>", s.color[0], s.color[1], s.color[2]);
                        }
                        let _ = write!(body, "<w:sz w:val=\"{}\"/></w:rPr>", ((s.size * 2.0).round() as i64).clamp(2, 3276));
                        for (k, t) in s.text.split('\t').enumerate() {
                            if k > 0 {
                                body.push_str("<w:tab/>");
                            }
                            if !t.is_empty() {
                                let _ = write!(body, "<w:t xml:space=\"preserve\">{}</w:t>", esc(t));
                            }
                        }
                        body.push_str("</w:r>");
                    }
                    body.push_str("</w:p>");
                }
                Block::Image { jpeg, w, h, indent, gap } => {
                    let n = media.len() + 1;
                    let k = ((p.h - p.top - 40.0) / h).min(1.0);
                    let (cx, cy) = ((w * k * 12700.0) as i64, (h * k * 12700.0) as i64);
                    let _ = write!(
                        body,
                        "<w:p><w:pPr><w:spacing w:before=\"{}\" w:after=\"0\"/><w:ind w:left=\"{}\"/>{sect}</w:pPr><w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\"><wp:extent cx=\"{cx}\" cy=\"{cy}\"/><wp:docPr id=\"{n}\" name=\"Picture {n}\"/><a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"><pic:pic><pic:nvPicPr><pic:cNvPr id=\"{n}\" name=\"Picture {n}\"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed=\"rId{n}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>",
                        tw(*gap), tw(*indent)
                    );
                    let _ = write!(rels, "<Relationship Id=\"rId{n}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/image{n}.jpg\"/>");
                    media.push((format!("word/media/image{n}.jpg"), jpeg));
                }
            }
        }
        if last_page {
            if p.blocks.is_empty() {
                body.push_str("<w:p/>");
            }
            body.push_str(&section);
        } else if p.blocks.is_empty() {
            let _ = write!(body, "<w:p><w:pPr>{section}</w:pPr></w:p>");
        }
    }
    const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
    const PKG: &str = "http://schemas.openxmlformats.org/package/2006";
    let doc = format!(
        "{HEAD}<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\" xmlns:w14=\"http://schemas.microsoft.com/office/word/2010/wordml\" xmlns:mc=\"http://schemas.openxmlformats.org/markup-compatibility/2006\" mc:Ignorable=\"w14\"><w:body>{body}</w:body></w:document>"
    );
    let types = format!(
        "{HEAD}<Types xmlns=\"{PKG}/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Default Extension=\"jpg\" ContentType=\"image/jpeg\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>"
    );
    let root = format!(
        "{HEAD}<Relationships xmlns=\"{PKG}/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/></Relationships>"
    );
    let rels = format!("{HEAD}<Relationships xmlns=\"{PKG}/relationships\">{rels}</Relationships>");
    let mut files: Vec<(String, &[u8])> = vec![
        ("[Content_Types].xml".into(), types.as_bytes()),
        ("_rels/.rels".into(), root.as_bytes()),
        ("word/document.xml".into(), doc.as_bytes()),
        ("word/_rels/document.xml.rels".into(), rels.as_bytes()),
    ];
    files.extend(media.iter().map(|(n, j)| (n.clone(), j.as_slice())));
    zip(&files).map_err(|e| e.to_string())
}

/// A .docx is a zip file; this writes just enough of the format.
fn zip(files: &[(String, &[u8])]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut dir = Vec::new();
    for (name, data) in files {
        // Pictures are compressed already.
        let store = name.ends_with(".jpg");
        let packed = if store {
            data.to_vec()
        } else {
            let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
            e.write_all(data)?;
            e.finish()?
        };
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let mut h = Vec::new();
        h.extend(20u16.to_le_bytes());
        h.extend(0u16.to_le_bytes());
        h.extend(if store { 0u16 } else { 8 }.to_le_bytes());
        h.extend([0, 0, 0x21, 0x5a]); // a fixed date: 2025-01-01
        h.extend(crc.sum().to_le_bytes());
        h.extend((packed.len() as u32).to_le_bytes());
        h.extend((data.len() as u32).to_le_bytes());
        h.extend((name.len() as u16).to_le_bytes());
        h.extend(0u16.to_le_bytes());
        dir.extend(b"PK\x01\x02\x14\x00");
        dir.extend(&h);
        dir.extend([0; 10]);
        dir.extend((out.len() as u32).to_le_bytes());
        dir.extend(name.as_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&h);
        out.extend(name.as_bytes());
        out.extend(packed);
    }
    let start = out.len() as u32;
    let n = (files.len() as u16).to_le_bytes();
    out.extend(&dir);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(n);
    out.extend(n);
    out.extend((dir.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    Ok(out)
}
