//! Developer check: rewrite every editable line with its own text and compare pictures.
use pdf_editor::{engine::*, model::*};
use std::{collections::BTreeMap, sync::Arc, time::Instant};
fn main() {
    for f in std::env::args().skip(1) {
        let t0 = Instant::now();
        let s = match Source::load(f.clone(), std::fs::read(&f).unwrap(), None) { Ok(s) => Arc::new(s), Err(LoadError::Other(e)) => { println!("{f}: {e}"); continue } _ => { println!("{f}: password"); continue } };
        let load = t0.elapsed();
        for idx in 0..s.pages.len().min(3) {
            let mut p = PageState { uid: 0, src: s.clone(), idx, rot: 0, objs: vec![], edits: BTreeMap::new(), fields: BTreeMap::new(), rev: 0 };
            let t1 = Instant::now();
            let a = render_page(&p, 1.5).unwrap();
            let tr = t1.elapsed();
            let t = s.text(idx);
            let mut own = 0;
            for (i, l) in t.lines.iter().enumerate().filter(|(_, l)| l.editable && !l.hidden) {
                own += l.font().encode(&l.text, t.used.get(&l.pieces[l.main].font_key)).is_some() as u32;
                let text = if std::env::var("CHANGE").is_ok() { l.text.replacen("the ", "their ", 1).replacen("Office", "Office LAN", 1).replacen("APs", "A", 1) } else { l.text.clone() };
                p.edits.insert(i, TextEdit { text, scale: 1.0, color: None, offset: [0.0; 2] });
            }
            let b = render_page(&p, 1.5).unwrap();
            let ink = |d: &Vec<u8>| d.chunks(4).filter(|c| c[0] < 160).count();
            let diff = a.2.chunks(4).zip(b.2.chunks(4)).filter(|(x, y)| x[0].abs_diff(y[0]) > 90).count();
            println!("{} p{} load {load:?} draw {tr:?} lines {} editable {} ownfont {own} ink {} diff {diff}", f.rsplit('/').next().unwrap(), idx + 1, t.lines.len(), p.edits.len(), ink(&a.2));
            if std::env::var("DUMP").is_ok() { for l in &t.lines { println!("   {:?} [{}]", l.text, l.font().name) } }
            for (n, r) in [("a", &a), ("b", &b)] { image::RgbaImage::from_raw(r.0 as u32, r.1 as u32, r.2.clone()).unwrap().save(format!("/tmp/t/rt_{}_{}_{n}.png", f.rsplit('/').next().unwrap(), idx + 1)).unwrap(); }
        }
    }
}
