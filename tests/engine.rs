use pdf_editor::{convert::{self, Format}, engine::*, model::*};
use std::{collections::BTreeMap, sync::Arc};

fn load(n: &str) -> Arc<Source> {
    let b = std::fs::read(format!("tests/{n}.pdf")).unwrap();
    Arc::new(Source::load(n.into(), b, None).unwrap_or_else(|_| panic!("load {n}")))
}
fn page(s: &Arc<Source>, idx: usize) -> PageState {
    PageState { uid: idx as u64, src: s.clone(), idx, rot: 0, objs: vec![], edits: BTreeMap::new(), fields: BTreeMap::new(), rev: 0 }
}
fn all(s: &Arc<Source>) -> Vec<PageState> {
    (0..s.pages.len()).map(|i| page(s, i)).collect()
}
fn obj(kind: Kind, rect: [f32; 4], rot: i32) -> Obj {
    let mut o = Obj { id: 1, rot, rect, kind, color: [200, 30, 30], width: 2.0 };
    o.refit();
    o
}
fn save(n: &str, b: &[u8]) -> Arc<Source> {
    std::fs::create_dir_all("/tmp/t/out").unwrap();
    std::fs::write(format!("/tmp/t/out/{n}.pdf"), b).unwrap();
    Arc::new(Source::load(n.into(), b.to_vec(), None).unwrap_or_else(|_| panic!("reload {n}")))
}
fn lines(s: &Source, i: usize) -> Vec<String> {
    s.text(i).lines.iter().map(|l| l.text.clone()).collect()
}
/// Every byte of the file with streams expanded, for "is it really gone" checks.
fn raw(s: &Source) -> String {
    let mut d = s.doc.clone();
    d.decompress();
    format!("{:?}", d.objects.values().map(|o| match o {
        lopdf::Object::Stream(s) => format!("{:?}{}", s.dict, String::from_utf8_lossy(&s.content)),
        o => format!("{o:?}"),
    }).collect::<Vec<_>>())
}
fn edit(s: &Source, i: usize, find: &str, to: &str) -> (usize, TextEdit) {
    let t = s.text(i);
    let (k, l) = t.lines.iter().enumerate().find(|(_, l)| l.text.contains(find)).unwrap();
    (k, TextEdit { text: l.text.replace(find, to), scale: 1.0, color: None, offset: [0.0; 2] })
}

#[test]
fn finds_text() {
    let s = load("a");
    let l = lines(&s, 0);
    assert_eq!(l, ["Warehouse network report", "The access points were installed in March.",
        "Account number 4417-8821 is confidential.", "Third line of the paragraph (with parens).", "Embedded subset font line"]);
    assert_eq!(lines(&load("objstm"), 0), l);
}

#[test]
fn edits_text_and_removes_the_old() {
    let s = load("a");
    let mut p = all(&s);
    p[0].edits.extend([edit(&s, 0, "March", "April"), edit(&s, 0, "report", "summary"), edit(&s, 0, "subset font line", "font subset line")]);
    let o = save("edited", &export(Some(&s), &p).unwrap());
    let l = lines(&o, 0);
    for w in ["The access points were installed in April.", "Warehouse network summary", "Embedded font subset line", "Account number 4417-8821 is confidential."] {
        assert!(l.iter().any(|x| x == w), "{w} not in {l:?}");
    }
    assert!(!raw(&o).contains("March") && !raw(&o).contains("4D61726368"));
    // An edited line can be edited again after reopening.
    let mut p = all(&o);
    p[0].edits.extend([edit(&o, 0, "April", "June")]);
    let o2 = save("edited2", &export(Some(&o), &p).unwrap());
    assert!(lines(&o2, 0).iter().any(|x| x.contains("June")));
}

#[test]
fn draws_objects_on_rotated_pages() {
    let s = load("a");
    let mut p = all(&s);
    let t = || Kind::Text { text: "Added “text” €5\nsecond".into(), size: 18.0, font: StdFont { family: Family::Serif, bold: true, italic: false } };
    for pg in &mut p[..2] {
        let r = pg.total_rot();
        pg.objs = vec![obj(t(), [50.0, 50.0, 0.0, 0.0], r), obj(Kind::Highlight, [50.0, 100.0, 200.0, 120.0], r),
            obj(Kind::Ink { strokes: vec![vec![[50.0, 300.0], [150.0, 350.0]]], arrow: true }, [0.0; 4], r),
            obj(Kind::Box { filled: false }, [250.0, 300.0, 350.0, 350.0], r),
            obj(Kind::Image(Arc::new(Picture { w: 2, h: 2, rgba: vec![255,0,0,255, 0,255,0,255, 0,0,255,255, 0,0,0,0], jpeg: None })), [400.0, 300.0, 460.0, 360.0], r)];
    }
    p[2].rot = 270;
    let r = p[2].total_rot();
    p[2].objs = vec![obj(t(), [50.0, 50.0, 0.0, 0.0], r)];
    let o = save("objects", &export(Some(&s), &p).unwrap());
    for i in 0..3 {
        assert!(lines(&o, i).iter().any(|x| x == "Added “text” €5"), "{:?}", lines(&o, i));
    }
    assert_eq!(o.pages[2].rot, p[2].total_rot());
}

#[test]
fn removes_reorders_and_merges() {
    let (a, b) = (load("a"), load("b"));
    let (pa, pb) = (all(&a), all(&b));
    let o = save("merged", &export(Some(&a), &[pb[1].clone(), pa[2].clone(), pa[0].clone(), pa[0].clone(), pb[0].clone()]).unwrap());
    assert_eq!(o.pages.len(), 5);
    assert_eq!(lines(&o, 0), ["Second file page 2"]);
    assert_eq!(lines(&o, 3), lines(&a, 0));
    assert_eq!(lines(&o, 4), ["Second file page 1"]);
    assert_eq!(o.fields(1).len(), a.fields(2).len());
    assert!(!raw(&o).contains("SECRETWORD"));
    // Inserting a page with a form keeps the form alive.
    let o = save("form_merged", &export(Some(&b), &[pb[0].clone(), pa[2].clone()]).unwrap());
    assert!(raw(&o).contains("fullname"));
    let x = save("extract", &export(None, &[pa[2].clone()]).unwrap());
    assert_eq!(lines(&x, 0)[0], "Form page");
}

#[test]
fn redaction_leaves_nothing_behind() {
    let a = load("a");
    let mut p = all(&a);
    p[0].objs = vec![obj(Kind::Redact, [70.0, 130.0, 330.0, 152.0], 0)];
    let r = p[2].total_rot();
    p[2].fields.insert(a.fields(2)[0].widget, "Private Person".into());
    p[2].objs = vec![obj(Kind::Redact, [600.0, 60.0, 720.0, 300.0], r)];
    let o = save("redacted", &export(Some(&a), &p).unwrap());
    let r = raw(&o);
    assert!(!r.contains("4417") && !r.contains("confidential") && !r.contains("Private Person"));
    assert!(lines(&o, 0).is_empty());
    assert_eq!(lines(&o, 1).len(), 1);
}

#[test]
fn fills_forms() {
    let a = load("a");
    let f = a.fields(2);
    assert_eq!(f.len(), 5, "{:?}", f.iter().map(|f| f.kind).collect::<Vec<_>>());
    let mut p = all(&a);
    for f in &f {
        let v = match f.kind { FieldKind::Text { .. } => "Michael Lí", FieldKind::Choice => "NY", FieldKind::Radio if f.on == "a" => "Off", _ => &f.on };
        p[2].fields.insert(f.widget, v.into());
    }
    let o = save("form", &export(Some(&a), &p).unwrap());
    let v: Vec<_> = o.fields(2).iter().map(|f| f.value.clone()).collect();
    assert!(v.contains(&"Michael Lí".to_string()) && v.contains(&"NY".to_string()) && v.contains(&"b".to_string()), "{v:?}");
    assert!(render_page(&p[2], 1.0).is_some());
}

#[test]
fn opens_protected_files() {
    let b = std::fs::read("tests/enc.pdf").unwrap();
    assert!(matches!(Source::load("x".into(), b.clone(), None), Err(LoadError::Password)));
    assert!(matches!(Source::load("x".into(), b.clone(), Some("no")), Err(LoadError::Password)));
    let s = Source::load("x".into(), b, Some("pw")).unwrap_or_else(|e| panic!("{}", match e { LoadError::Password => "pw".into(), LoadError::Other(s) => s }));
    assert_eq!(lines(&s, 0).len(), 5);
    assert!(render_page(&page(&Arc::new(s), 0), 1.0).unwrap().2.iter().any(|b| *b < 100));
    let s = load("enc4");
    assert_eq!(lines(&s, 0).len(), 5);
    let out = export(Some(&s), &all(&s)).unwrap();
    std::fs::create_dir_all("/tmp/t/out").unwrap();
    std::fs::write("/tmp/t/out/lock4.pdf", &out).unwrap();
    assert!(Source::load("x".into(), out, None).is_ok_and(|s| s.was_encrypted));
    assert!(Source::load("junk".into(), b"hello".to_vec(), None).is_err());
}

#[test]
fn resaving_unchanged_keeps_everything() {
    let a = load("a");
    let o = save("same", &export(Some(&a), &all(&a)).unwrap());
    let r = raw(&o);
    assert!(r.contains("Intro") || a.doc.catalog().unwrap().has(b"Outlines") == o.doc.catalog().unwrap().has(b"Outlines"));
    for i in 0..3 {
        assert_eq!(render_page(&page(&a, i), 1.0), render_page(&page(&o, i), 1.0));
    }
    let b = Arc::new(Source::blank(612.0, 792.0));
    save("blank", &export(Some(&b), &all(&b)).unwrap());
}

#[test]
fn protected_files_stay_protected() {
    let b = std::fs::read("tests/enc.pdf").unwrap();
    let s = Arc::new(Source::load("x".into(), b, Some("pw")).ok().unwrap());
    let plain = load("b");
    let mut mixed = all(&plain);
    mixed.push(page(&s, 0));
    let outs = [export(Some(&s), &all(&s)).unwrap(), extract(&[page(&s, 0)]).unwrap(), export(Some(&plain), &mixed).unwrap()];
    for (i, o) in outs.into_iter().enumerate() {
        std::fs::write(format!("/tmp/t/out/lock{i}.pdf"), &o).unwrap();
        assert!(matches!(Source::load("x".into(), o.clone(), None), Err(LoadError::Password)));
        let r = Source::load("x".into(), o, Some("pw")).ok().unwrap();
        assert!(lines(&r, if i == 2 { 2 } else { 0 }).iter().any(|l| l.contains("4417")));
    }
}

#[test]
fn exports_other_formats() {
    let a = load("c");
    let mut p = all(&a);
    p[0].edits.extend([edit(&a, 0, "March", "April")]);
    let name = a.fields(2).into_iter().find(|f| matches!(f.kind, FieldKind::Text { .. })).unwrap();
    p[2].fields.insert(name.widget, "Filled In".into());
    let t = String::from_utf8(convert::document(&p, Format::Text).unwrap()).unwrap();
    assert!(t.contains("installed in April.") && !t.contains("March") && t.contains("Filled In"), "{t}");
    // Redacted text must not come out through the back door.
    p[0].objs = vec![obj(Kind::Redact, [70.0, 130.0, 330.0, 152.0], 0)];
    for f in [Format::Text, Format::Web, Format::Word] {
        let b = convert::document(&p, f).unwrap();
        std::fs::write(format!("/tmp/t/out/conv.{f:?}"), &b).unwrap();
        assert!(!String::from_utf8_lossy(&b).contains("4417"));
    }
    assert!(!lines(&settled(&p, false).unwrap(), 0).iter().any(|l| l.contains("4417")));
    assert!(image::load_from_memory(&convert::picture(&p[0], Format::Png).unwrap()).unwrap().width() >= 1699);
    let ex = extract(&p).unwrap();
    assert!(!raw(&Source::load("x".into(), ex, None).ok().unwrap()).contains("4417"));
}

#[test]
fn form_boxes_stay_fillable() {
    let (c, b) = (load("c"), load("b"));
    let n = c.fields(2).len();
    let check = |name: &str, out: Vec<u8>, idx: usize, n: usize| {
        let o = save(name, &out);
        assert_eq!(o.fields(idx).len(), n, "{name}");
        let af = o.doc.catalog().unwrap().get(b"AcroForm").map(|a| o.doc.dereference(a).unwrap().1.as_dict().unwrap().clone()).unwrap();
        assert!(!af.get(b"Fields").and_then(|f| o.doc.dereference(f).unwrap().1.as_array()).unwrap().is_empty());
        // And can be filled in again.
        let mut p = all(&o);
        let f = o.fields(idx).into_iter().find(|f| matches!(f.kind, FieldKind::Text { .. })).unwrap();
        p[idx].fields.insert(f.widget, "second time".into());
        let o2 = save(&format!("{name}2"), &export(Some(&o), &p).unwrap());
        assert!(o2.fields(idx).iter().any(|f| f.value == "second time"));
    };
    let mut p = all(&c);
    let name = c.fields(2).into_iter().find(|f| matches!(f.kind, FieldKind::Text { .. })).unwrap();
    p[2].fields.insert(name.widget, "first".into());
    p[2].objs = vec![obj(Kind::Highlight, [70.0, 80.0, 200.0, 100.0], 0)];
    check("fill_save", export(Some(&c), &p).unwrap(), 2, n);
    check("fill_extract", extract(&p[2..]).unwrap(), 0, n);
    check("fill_merge", export(Some(&b), &[page(&b, 0), p[2].clone()]).unwrap(), 1, n);
    check("fill_copy", export(Some(&c), &[p[2].clone(), p[2].clone()]).unwrap(), 1, n);
    // Redacting the heading leaves the boxes; redacting a box removes it.
    p[2].objs = vec![obj(Kind::Redact, [70.0, 75.0, 200.0, 100.0], 0)];
    check("fill_redact", export(Some(&c), &p).unwrap(), 2, n);
    p[2].rot = 90;
    check("fill_redact_turned", export(Some(&c), &p).unwrap(), 2, n);
    p[2].rot = 0;
    p[2].objs = vec![obj(Kind::Redact, [60.0, 185.0, 90.0, 195.0], 0)];
    let o = save("fill_redact_box", &export(Some(&c), &p).unwrap());
    assert_eq!(o.fields(2).len(), n - 1);
    let w = String::from_utf8(convert::document(&p[2..], Format::Web).unwrap()).unwrap();
    assert!(w.contains("value=\"first\"") && w.contains("<select") && w.contains("type=\"radio\""), "{w}");
}

#[test]
fn moves_existing_text() {
    let a = load("a");
    let mut p = all(&a);
    let (i, mut e) = edit(&a, 0, "installed", "installed");
    e.offset = [40.0, -200.0];
    p[0].edits.insert(i, e);
    let was = a.text(0).lines[i].m;
    let o = save("moved", &export(Some(&a), &p).unwrap());
    let t = o.text(0);
    let hits: Vec<_> = t.lines.iter().filter(|l| l.text == "The access points were installed in March.").collect();
    assert_eq!(hits.len(), 1);
    assert!((hits[0].m.0[4] - was.0[4] - 40.0).abs() < 0.01 && (hits[0].m.0[5] - was.0[5] + 200.0).abs() < 0.01);
}

#[test]
fn reads_bookmarks_and_links() {
    let c = load("c");
    let marks: Vec<_> = c.outline.iter().map(|m| (m.title.as_str(), m.page)).collect();
    assert_eq!(marks, [("Intro", Some(0)), ("Secret page", Some(1))]);
    let l = load("links");
    let to: Vec<_> = l.links(0).into_iter().map(|x| x.1).collect();
    assert_eq!(to, [LinkTo::Web("https://example.com/a?b=1".into()), LinkTo::Page(1)]);
}

#[test]
fn sets_and_removes_passwords() {
    let b = load("b");
    let o = export_locked(Some(&b), &all(&b), &Lock::Password("s3cret ü".into())).unwrap();
    std::fs::create_dir_all("/tmp/t/out").unwrap();
    std::fs::write("/tmp/t/out/newlock.pdf", &o).unwrap();
    assert!(!String::from_utf8_lossy(&o).contains("Second file"));
    assert!(matches!(Source::load("x".into(), o.clone(), None), Err(LoadError::Password)));
    assert!(matches!(Source::load("x".into(), o.clone(), Some("wrong")), Err(LoadError::Password)));
    let s = Arc::new(Source::load("x".into(), o, Some("s3cret ü")).ok().unwrap());
    assert_eq!(lines(&s, 0), ["Second file page 1"]);
    assert!(!s.restricted());
    let open = export_locked(Some(&s), &all(&s), &Lock::Remove).unwrap();
    assert!(Source::load("x".into(), open, None).is_ok_and(|s| !s.was_encrypted));
}
