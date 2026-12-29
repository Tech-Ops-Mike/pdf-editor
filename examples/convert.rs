//! convert input.pdf output.docx|txt|html
use pdf_editor::{convert::*, engine::*, model::*};
use std::sync::Arc;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let s = Arc::new(Source::load("x".into(), std::fs::read(&a[1]).unwrap(), None).ok().unwrap());
    let p: Vec<PageState> = (0..s.pages.len()).map(|idx| PageState { uid: 0, src: s.clone(), idx, rot: 0, objs: vec![], edits: Default::default(), fields: Default::default(), rev: 0 }).collect();
    let f = Format::ALL.iter().find(|f| a[2].ends_with(f.2)).unwrap().0;
    std::fs::write(&a[2], if f.picture() { picture(&p[0], f) } else { document(&p, f) }.unwrap()).unwrap();
}
