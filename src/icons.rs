//! Toolbar icons, drawn as strokes on a 20 × 20 grid so they stay sharp at any scale.
use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, vec2};

use crate::app::Tool;

pub fn tool(p: &egui::Painter, r: Rect, t: Tool, c: Color32) {
    let k = r.width() / 20.0;
    let a = |x: f32, y: f32| -> Pos2 { r.min + vec2(x * k, y * k) };
    let st = Stroke::new(1.5 * k, c);
    let line = |v: &[(f32, f32)]| {
        p.add(Shape::line(v.iter().map(|q| a(q.0, q.1)).collect(), st));
    };
    let glyph = |ch: &str, at: Pos2, size: f32| {
        p.text(at, egui::Align2::CENTER_CENTER, ch, egui::FontId::new(size * k, egui::FontFamily::Name("serif-b".into())), c);
    };
    match t {
        Tool::Select => {
            p.add(Shape::closed_line(
                [(5., 2.5), (5., 15.5), (8.4, 12.4), (10.6, 17.2), (12.8, 16.2), (10.6, 11.6), (15., 11.4)].map(|q| a(q.0, q.1)).to_vec(),
                st,
            ));
        }
        Tool::EditText => {
            glyph("A", a(7.5, 10.), 15.);
            line(&[(13.5, 3.), (17.5, 3.)]);
            line(&[(15.5, 3.), (15.5, 17.)]);
            line(&[(13.5, 17.), (17.5, 17.)]);
        }
        Tool::Text => {
            line(&[(4., 6.5), (4., 4.), (16., 4.), (16., 6.5)]);
            line(&[(10., 4.), (10., 16.5)]);
            line(&[(7.5, 16.5), (12.5, 16.5)]);
        }
        Tool::Highlight => {
            p.rect_filled(Rect::from_min_max(a(2.5, 14.5), a(17.5, 18.)), 1.0, Color32::from_rgb(250, 214, 50));
            line(&[(6., 12.5), (13., 3.), (16.5, 5.6), (9.5, 14.5), (5.6, 14.8), (6., 12.5)]);
        }
        Tool::Pen => {
            line(&[(3.5, 16.5), (4.6, 12.4), (13.8, 3.2), (16.8, 6.2), (7.6, 15.4), (3.5, 16.5)]);
            line(&[(11.8, 5.2), (14.8, 8.2)]);
        }
        Tool::Line => line(&[(3.5, 16.5), (16.5, 3.5)]),
        Tool::Arrow => {
            line(&[(3.5, 16.5), (16., 4.)]);
            line(&[(8.5, 3.8), (16.2, 3.8), (16.2, 11.5)]);
        }
        Tool::Box => {
            p.rect_stroke(Rect::from_min_max(a(3., 4.5), a(17., 15.5)), 1.0, st, egui::StrokeKind::Middle);
        }
        Tool::Cover => {
            p.rect_stroke(Rect::from_min_max(a(3., 4.5), a(17., 15.5)), 1.0, st, egui::StrokeKind::Middle);
            for i in 0..3 {
                let x = 6.0 + i as f32 * 3.6;
                line(&[(x - 1.6, 13.), (x + 2.6, 7.)]);
            }
        }
        Tool::Check => line(&[(3.5, 11.), (8., 15.5), (17., 4.5)]),
        Tool::Cross => {
            line(&[(4.5, 4.5), (15.5, 15.5)]);
            line(&[(15.5, 4.5), (4.5, 15.5)]);
        }
        Tool::Redact => {
            line(&[(3., 4.), (17., 4.)]);
            p.rect_filled(Rect::from_min_max(a(3., 7.), a(17., 12.5)), 0.5, c);
            line(&[(3., 15.8), (12., 15.8)]);
        }
        Tool::Image => {
            p.rect_stroke(Rect::from_min_max(a(2.5, 4.), a(17.5, 16.)), 1.5, st, egui::StrokeKind::Middle);
            p.circle_stroke(a(7., 8.), 1.5 * k, st);
            line(&[(3., 15.), (8.5, 10.8), (11., 13.), (14., 9.5), (17.2, 13.)]);
        }
        Tool::Sign => {
            line(&[(2.5, 12.5), (4.5, 7.), (6.5, 4.), (7.6, 5.2), (6., 10.), (5.2, 14.), (7.5, 11.), (9.2, 9.8), (9.4, 12.6), (11.4, 10.4), (12.4, 12.4), (14.4, 10.8), (17.5, 11.6)]);
            line(&[(3., 17.), (17., 17.)]);
        }
    }
}
