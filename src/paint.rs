//! Shows the movable objects on screen the same way the engine writes them to the file.
use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{self, Color32, FontFamily, FontId, Pos2, Rect, Shape, Stroke, epaint, pos2, vec2};
use pdf_editor::engine::arrow_head;
use pdf_editor::model::*;

pub fn install_fonts(ctx: &egui::Context) {
    let mut f = egui::FontDefinitions::default();
    let files: [(&str, &'static [u8]); 6] = [
        ("sans", include_bytes!("../assets/LiberationSans-Regular.ttf")),
        ("sans-b", include_bytes!("../assets/LiberationSans-Bold.ttf")),
        ("serif", include_bytes!("../assets/LiberationSerif-Regular.ttf")),
        ("serif-b", include_bytes!("../assets/LiberationSerif-Bold.ttf")),
        ("mono", include_bytes!("../assets/LiberationMono-Regular.ttf")),
        ("mono-b", include_bytes!("../assets/LiberationMono-Bold.ttf")),
    ];
    for (n, b) in files {
        f.font_data.insert(n.into(), Arc::new(egui::FontData::from_static(b)));
        f.families.insert(FontFamily::Name(n.into()), vec![n.into()]);
    }
    for (n, _, b) in SIGNATURES {
        f.font_data.insert(n.into(), Arc::new(egui::FontData::from_static(b)));
        f.families.insert(FontFamily::Name(n.into()), vec![n.into()]);
    }
    ctx.set_fonts(f);
}

/// Handwriting for typed signatures: key, relative size, font file.
pub const SIGNATURES: [(&str, f32, &[u8]); 4] = [
    ("sign-vibes", 1.0, include_bytes!("../assets/sign-great-vibes.ttf")),
    ("sign-dancing", 0.85, include_bytes!("../assets/sign-dancing-script.ttf")),
    ("sign-sacramento", 1.05, include_bytes!("../assets/sign-sacramento.ttf")),
    ("sign-caveat", 0.95, include_bytes!("../assets/sign-caveat.ttf")),
];

/// Whether `s` has characters that handwriting style `style` can't draw.
pub fn missing(style: usize, s: &str) -> bool {
    use skrifa::MetadataProvider;
    let Ok(f) = skrifa::FontRef::new(SIGNATURES[style].2) else { return true };
    let map = f.charmap();
    s.chars().any(|c| !c.is_whitespace() && map.map(c).is_none())
}

/// Collects letter shapes, shifted to where the pen is.
#[derive(Default)]
struct Pen {
    x: f32,
    at: [f32; 2],
    start: [f32; 2],
    /// Each curve as four points; lines and simpler curves are raised to match.
    curves: Vec<[[f32; 2]; 4]>,
}

impl skrifa::outline::OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.at = [x + self.x, -y];
        self.start = self.at;
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let (a, b) = (self.at, [x + self.x, -y]);
        self.curves.push([a, a, b, b]);
        self.at = b;
    }
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (a, c, b) = (self.at, [cx + self.x, -cy], [x + self.x, -y]);
        let mix = |p: [f32; 2]| [p[0] + (c[0] - p[0]) * 2.0 / 3.0, p[1] + (c[1] - p[1]) * 2.0 / 3.0];
        self.curves.push([a, mix(a), mix(b), b]);
        self.at = b;
    }
    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let end = [x + self.x, -y];
        self.curves.push([self.at, [ax + self.x, -ay], [bx + self.x, -by], end]);
        self.at = end;
    }
    fn close(&mut self) {
        let (a, b) = (self.at, self.start);
        self.curves.push([a, a, b, b]);
        self.at = b;
    }
}

/// The typed name as a transparent picture, sharp enough for print.
pub fn signature(style: usize, text: &str, color: [u8; 3]) -> Option<Picture> {
    use skrifa::{MetadataProvider, instance::{LocationRef, Size}, outline::DrawSettings};
    let f = skrifa::FontRef::new(SIGNATURES[style].2).ok()?;
    let size = Size::new(260.0);
    let (map, metrics, shapes) = (f.charmap(), f.glyph_metrics(size, LocationRef::default()), f.outline_glyphs());
    let mut pen = Pen::default();
    for c in text.trim().chars() {
        let Some(id) = map.map(c) else { continue };
        if let Some(g) = shapes.get(id) {
            g.draw(DrawSettings::unhinted(size, LocationRef::default()), &mut pen).ok()?;
        }
        pen.x += metrics.advance_width(id).unwrap_or(0.0);
    }
    let b = pen.curves.iter().flatten().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
        [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
    });
    if pen.curves.is_empty() || b[2] <= b[0] || b[3] <= b[1] {
        return None;
    }
    let k = (2400.0 / (b[2] - b[0])).min(1.0);
    let (w, h) = (((b[2] - b[0]) * k).ceil() as usize + 3, ((b[3] - b[1]) * k).ceil() as usize + 3);
    let mut r = ab_glyph_rasterizer::Rasterizer::new(w, h);
    for c in &pen.curves {
        let p = c.map(|p| ab_glyph_rasterizer::point((p[0] - b[0]) * k + 1.0, (p[1] - b[1]) * k + 1.0));
        r.draw_cubic(p[0], p[1], p[2], p[3]);
    }
    let mut rgba: Vec<u8> = [color[0], color[1], color[2], 0].repeat(w * h);
    r.for_each_pixel(|i, a| {
        if let Some(p) = rgba.get_mut(i * 4 + 3) {
            *p = (a.abs().min(1.0) * 255.0) as u8;
        }
    });
    Some(Picture { w: w as u32, h: h as u32, rgba, jpeg: None })
}

fn family(f: StdFont) -> FontFamily {
    FontFamily::Name(
        match (f.family, f.bold) {
            (Family::Sans, false) => "sans",
            (Family::Sans, true) => "sans-b",
            (Family::Serif, false) => "serif",
            (Family::Serif, true) => "serif-b",
            (Family::Mono, false) => "mono",
            (Family::Mono, true) => "mono-b",
        }
        .into(),
    )
}

/// Font whose letters come out `px` per em wide on screen.
pub fn font_id(ctx: &egui::Context, f: StdFont, px: f32) -> FontId {
    let f = StdFont { italic: false, ..f };
    let key = egui::Id::unique(("em", f.index()));
    let k: f32 = ctx.data(|d| d.get_temp(key)).unwrap_or_else(|| {
        let s = "Hamburgefonstiv 0123456789";
        let w = ctx.fonts_mut(|x| x.layout_no_wrap(s.into(), FontId::new(200.0, family(f)), Color32::BLACK).size().x);
        let k = f.width(s) as f32 * 200.0 / w.max(1.0);
        ctx.data_mut(|d| d.insert_temp(key, k));
        k
    });
    FontId::new((px * k).clamp(1.0, 1500.0), family(f))
}

/// Distance from the top of a laid-out text to its first baseline.
pub fn baseline(g: &egui::Galley) -> f32 {
    g.rows.first().map_or(0.0, |r| r.pos.y + r.glyphs.first().map_or(r.size.y * 0.8, |g| g.pos.y))
}

/// Object space → screen.
pub fn screen_map(ps: &PageState, rot: i32, rect: Rect, zoom: f32) -> M {
    view_to_user(ps.crop(), rot)
        .then(ps.to_user().inv())
        .then(M([zoom as f64, 0.0, 0.0, zoom as f64, rect.min.x as f64, rect.min.y as f64]))
}

pub fn at(m: M, x: f32, y: f32) -> Pos2 {
    let (x, y) = m.at(x as f64, y as f64);
    pos2(x as f32, y as f32)
}

pub fn quad(m: M, r: [f64; 4]) -> Vec<Pos2> {
    [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])]
        .iter()
        .map(|p| {
            let (x, y) = m.at(p.0, p.1);
            pos2(x as f32, y as f32)
        })
        .collect()
}

pub fn screen_rect(m: M, r: [f32; 4]) -> Rect {
    Rect::from_two_pos(at(m, r[0], r[1]), at(m, r[2], r[3]))
}

pub fn c32(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

#[derive(Default)]
pub struct Pictures(HashMap<usize, egui::TextureHandle>, HashMap<usize, Arc<Picture>>);

impl Pictures {
    fn get(&mut self, ctx: &egui::Context, p: &Arc<Picture>) -> egui::TextureId {
        self.0
            .entry(Arc::as_ptr(p) as usize)
            .or_insert_with(|| {
                // `load_picture` already limits the size.
                let im = egui::ColorImage::from_rgba_unmultiplied([p.w as usize, p.h as usize], &p.rgba);
                ctx.load_texture("picture", im, egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear)))
            })
            .id()
    }
    /// The same picture without color.
    pub fn gray(&mut self, p: &Arc<Picture>) -> Arc<Picture> {
        self.1
            .entry(Arc::as_ptr(p) as usize)
            .or_insert_with(|| {
                let mut rgba = p.rgba.clone();
                crate::print::to_gray(&mut rgba);
                Arc::new(Picture { w: p.w, h: p.h, rgba, jpeg: None })
            })
            .clone()
    }
    pub fn clear(&mut self) {
        self.0.clear();
        self.1.clear();
    }
}

pub fn obj(p: &egui::Painter, pics: &mut Pictures, o: &Obj, m: M) {
    let zoom = m.0[0].hypot(m.0[1]) as f32;
    let col = c32(o.color);
    let r = screen_rect(m, o.rect);
    match &o.kind {
        Kind::Text { text, size, font } => {
            let id = font_id(p.ctx(), *font, size * zoom);
            let ang = (m.0[1] as f32).atan2(m.0[0] as f32);
            for (i, l) in encodable(text).split('\n').enumerate() {
                if l.is_empty() {
                    continue;
                }
                let g = p.layout_no_wrap(l.into(), id.clone(), col);
                let y = o.rect[1] + (i as f32 * LINE_HEIGHT as f32 + font.ascent() as f32) * size;
                let b = baseline(&g);
                let pos = at(m, o.rect[0], y) - vec2(-b * ang.sin(), b * ang.cos());
                p.add(epaint::TextShape { angle: ang, ..epaint::TextShape::new(pos, g, col) });
            }
        }
        Kind::Highlight => {
            p.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(o.color[0], o.color[1], o.color[2], 105));
        }
        Kind::Box { filled: true } | Kind::Cover => {
            p.rect_filled(r, 0.0, col);
        }
        Kind::Box { filled: false } => {
            p.rect_stroke(r, 0.0, Stroke::new((o.width * zoom).max(0.5), col), egui::StrokeKind::Middle);
        }
        Kind::Redact => {
            p.rect_filled(r, 0.0, Color32::BLACK);
            if r.width() > 60.0 && r.height() > 12.0 {
                let f = FontId::proportional((r.height() * 0.6).clamp(8.0, 13.0));
                p.text(r.center(), egui::Align2::CENTER_CENTER, "REDACT", f, Color32::from_gray(150));
            }
        }
        Kind::Ink { strokes, arrow } => {
            let st = Stroke::new((o.width * zoom).max(0.5), col);
            for s in strokes {
                let pts: Vec<Pos2> = s.iter().map(|q| at(m, q[0], q[1])).collect();
                match pts[..] {
                    [] => {}
                    [a] => {
                        p.circle_filled(a, st.width / 2.0, col);
                    }
                    _ => {
                        for e in [pts[0], pts[pts.len() - 1]] {
                            p.circle_filled(e, st.width / 2.0, col);
                        }
                        p.add(Shape::line(pts, st));
                    }
                }
                if *arrow && let [a, b] = s[..] {
                    let [l, r] = arrow_head(a, b, o.width);
                    p.add(Shape::line(vec![at(m, l[0], l[1]), at(m, b[0], b[1]), at(m, r[0], r[1])], st));
                }
            }
        }
        Kind::Image(pic) => {
            let id = pics.get(p.ctx(), pic);
            let mut mesh = epaint::Mesh::with_texture(id);
            let q = quad(m, o.rect.map(|v| v as f64));
            for (pt, uv) in q.into_iter().zip([pos2(0., 0.), pos2(1., 0.), pos2(1., 1.), pos2(0., 1.)]) {
                mesh.vertices.push(epaint::Vertex { pos: pt, uv, color: Color32::WHITE });
            }
            mesh.indices = vec![0, 1, 2, 0, 2, 3];
            p.add(Shape::mesh(mesh));
        }
    }
}
