//! Times the slow parts: cargo run --release --example bench -- file.pdf
use pdf_editor::{engine::*, model::*};
use std::{sync::Arc, time::Instant};
fn ms(t: Instant) -> f64 { t.elapsed().as_secs_f64() * 1000.0 }
fn rss() -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    s.lines().find(|l| l.starts_with("VmRSS")).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok()).unwrap_or(0) / 1024
}
fn main() {
    for f in std::env::args().skip(1) {
        let data = std::fs::read(&f).unwrap();
        println!("{f}: {} KB, before {} MB", data.len() / 1024, rss());
        let t = Instant::now();
        let s = Arc::new(Source::load("x".into(), data, None).ok().unwrap());
        println!("  open {:.0} ms, {} pages, {} MB", ms(t), s.pages.len(), rss());
        let pages: Vec<PageState> = (0..s.pages.len()).map(|i| PageState { uid: i as u64, src: s.clone(), idx: i, rot: 0, objs: vec![], edits: Default::default(), fields: Default::default(), rev: 0 }).collect();
        let n = pages.len().min(20);
        for (what, k) in [("page at 130%", 1.3), ("thumbnail", 0.2)] {
            let t = Instant::now();
            for p in &pages[..n] { render_page(p, k); }
            println!("  {what}: {:.1} ms each, {} MB", ms(t) / n as f64, rss());
        }
        let t = Instant::now();
        let texts: Vec<_> = (0..s.pages.len()).map(|i| s.text(i)).collect();
        println!("  read all text {:.0} ms, {} MB", ms(t), rss());
        drop(texts);
        let mut e = pages[0].clone();
        if let Some(l) = s.text(0).lines.first() {
            e.edits.insert(0, TextEdit { text: l.text.clone(), scale: 1.0, color: None, offset: [0.0, 5.0] });
            let t = Instant::now();
            for _ in 0..10 { render_page(&e, 1.3); }
            println!("  redraw an edited page {:.1} ms", ms(t) / 10.0);
        }
        let t = Instant::now();
        for _ in 0..100 { std::hint::black_box(pages.clone()); }
        println!("  copy the page list {:.0} us", ms(t) * 10.0);
        let t = Instant::now();
        let out = export(Some(&s), &pages).unwrap();
        println!("  save {:.0} ms, {} KB, {} MB", ms(t), out.len() / 1024, rss());
    }
}
