//! Feeds damaged PDFs through loading, text, forms, drawing and saving. Panics are caught
//! by the engine; what this looks for is anything that kills the process or never ends.
use pdf_editor::{engine::*, model::*};
use std::{collections::BTreeMap, sync::Arc, time::Instant};
fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    let secs: u64 = std::env::var("SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(60);
    let files: Vec<Vec<u8>> = std::env::args().skip(1).map(|f| std::fs::read(f).unwrap()).collect();
    std::thread::Builder::new().stack_size(64 << 20).spawn(move || run(files, secs)).unwrap().join().unwrap();
}
fn run(files: Vec<Vec<u8>>, secs: u64) {
    let mut r = 0x9E3779B97F4A7C15u64;
    let mut rnd = move |n: usize| { r ^= r << 13; r ^= r >> 7; r ^= r << 17; (r % n.max(1) as u64) as usize };
    let words: [&[u8]; 12] = [b"-1", b"99999999999", b"1e38", b"null", b"[[[[", b"<<<<", b"Do ", b"q ", b"0 0 R", b"1 0 R", b"/Kids", b"/Parent"];
    let (t, mut n, mut ok, mut slow) = (Instant::now(), 0, 0, 0.0f64);
    while t.elapsed().as_secs() < secs {
        let mut b = files[rnd(files.len())].clone();
        for _ in 0..1 + rnd(12) {
            let i = rnd(b.len());
            match rnd(5) {
                0 => b[i] = rnd(256) as u8,
                1 => { let w = words[rnd(12)]; for (k, c) in w.iter().enumerate() { if i + k < b.len() { b[i + k] = *c } } }
                2 => { let e = (i + rnd(200)).min(b.len()); b.drain(i..e); }
                3 => { let e = (i + rnd(400)).min(b.len()); let c = b[i..e].to_vec(); let j = rnd(b.len()); b.splice(j..j, c); }
                _ => if b[i].is_ascii_digit() { b[i] = b'0' + rnd(10) as u8 },
            }
            if b.is_empty() { b.push(0) }
        }
        std::fs::write("/tmp/fuzz-last.pdf", &b).unwrap();
        let t1 = Instant::now();
        n += 1;
        if let Ok(s) = Source::load("f".into(), b, None) {
            ok += 1;
            let s = Arc::new(s);
            let mut pages = vec![];
            for idx in 0..s.pages.len().min(3) {
                let mut p = PageState { uid: 0, src: s.clone(), idx, rot: 90, objs: vec![], edits: BTreeMap::new(), fields: BTreeMap::new(), rev: 0 };
                render_page(&p, 0.5);
                for (i, l) in s.text(idx).lines.iter().enumerate().filter(|(_, l)| l.editable).take(20) { p.edits.insert(i, TextEdit { text: l.text.replace('e', "xy"), scale: 1.1, color: None, offset: [0.0; 2] }); }
                for f in s.fields(idx) { p.fields.insert(f.widget, "On".into()); }
                render_page(&p, 0.5);
                pages.push(p);
            }
            let _ = export(Some(&s), &pages);
            let _ = extract(&pages);
            for f in [pdf_editor::convert::Format::Word, pdf_editor::convert::Format::Web, pdf_editor::convert::Format::Text] { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pdf_editor::convert::document(&pages, f))); }
        }
        let d = t1.elapsed().as_secs_f64();
        if d > slow { slow = d; std::fs::copy("/tmp/fuzz-last.pdf", "/tmp/fuzz-slow.pdf").unwrap(); }
    }
    println!("{n} damaged files, {ok} opened, slowest {slow:.2} s, no crashes");
}
