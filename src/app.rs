//! The window: opening and saving, the page list, tools and everything the mouse does.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Key as K, Modifiers, Pos2, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, pos2, vec2,
};
use pdf_editor::convert::{self, Format};
use pdf_editor::engine::{LinkTo, Lock, Field, FieldKind, LoadError, Source, export_locked, extract, load_picture};
use pdf_editor::model::*;
use pdf_editor::text::PageText;

use crate::print::{self, Fit as PaperFit, Options, Printer, Setup, Sheet, Sides};
use crate::paint::{self, Pictures, c32};
use crate::render::{GRAY, Job, Key, PRINT, Renderer};

const ACCENT: Color32 = Color32::from_rgb(30, 118, 130);
const GAP: f32 = 18.0;
/// Screen points per PDF point at 100 %.
const BASE: f32 = 96.0 / 72.0;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Tool {
    Select,
    EditText,
    Text,
    Highlight,
    Pen,
    Line,
    Arrow,
    Box,
    Check,
    Cross,
    Cover,
    Redact,
    Image,
    Sign,
}

impl Tool {
    const ALL: [(Tool, &'static str, &'static str); 14] = [
        (Tool::Select, "Select", "Select and move things, copy text, fill in forms (V)"),
        (Tool::EditText, "Edit text", "Change text that is already in the PDF (E)"),
        (Tool::Text, "Add text", "Click where the new text should go (T)"),
        (Tool::Highlight, "Highlight", "Highlight, underline or strike out text (H)"),
        (Tool::Pen, "Draw", "Draw freehand (P)"),
        (Tool::Line, "Line", "Draw a straight line (L)"),
        (Tool::Arrow, "Arrow", "Draw an arrow (A)"),
        (Tool::Box, "Box", "Draw a rectangle (B)"),
        (Tool::Check, "Check", "Click to add a checkmark (K)"),
        (Tool::Cross, "X mark", "Click to add an X (X)"),
        (Tool::Cover, "Cover", "Hide something behind a plain box. The content underneath stays in the file (C)"),
        (Tool::Redact, "Redact", "Black out and permanently remove content when saving (R)"),
        (Tool::Image, "Image", "Place a PNG or JPEG picture (I)"),
        (Tool::Sign, "Sign", "Type or draw your signature and place it (S)"),
    ];
    fn key(self) -> K {
        match self {
            Tool::Select => K::V,
            Tool::EditText => K::E,
            Tool::Text => K::T,
            Tool::Highlight => K::H,
            Tool::Pen => K::P,
            Tool::Line => K::L,
            Tool::Arrow => K::A,
            Tool::Box => K::B,
            Tool::Check => K::K,
            Tool::Cross => K::X,
            Tool::Cover => K::C,
            Tool::Redact => K::R,
            Tool::Image => K::I,
            Tool::Sign => K::S,
        }
    }
}

struct Doc {
    base: Arc<Source>,
    path: Option<PathBuf>,
    pages: Vec<PageState>,
    undo: Vec<Vec<PageState>>,
    redo: Vec<Vec<PageState>>,
    dirty: bool,
    /// Bumped on every change, to tell whether anything happened while a save was running.
    edits: u64,
    lock: Lock,
}

#[derive(Clone, PartialEq)]
enum Target {
    Obj(u64),
    Line(usize),
    Field(Field_),
}

/// `Field` minus what comparison doesn't need.
#[derive(Clone)]
struct Field_(Field);
impl PartialEq for Field_ {
    fn eq(&self, o: &Self) -> bool {
        self.0.widget == o.0.widget
    }
}

struct Editing {
    uid: u64,
    target: Target,
    buf: String,
    before: String,
    /// First frame: grab the keyboard.
    fresh: bool,
    scale: f64,
    color: Option<[u8; 3]>,
    /// Existing text only: how far it has been dragged since typing began, in user space.
    shift: [f64; 2],
}

#[derive(Clone)]
enum Drag {
    None,
    Move { last: [f32; 2], moved: bool },
    Resize,
    /// View-space points.
    Draw(Vec<[f32; 2]>),
    Rect([f32; 2], [f32; 2]),
    Text([f32; 2], [f32; 2]),
    /// A line of existing text, picked up without typing in it.
    Line([f32; 2]),
}

enum PrinterMsg {
    List(Vec<String>, Option<String>),
    Sheet(String, Result<Printer, String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Which {
    All,
    Selected,
    Range,
}

/// The print window.
struct Preview {
    printers: Option<Vec<String>>,
    name: String,
    setup: Setup,
    /// `None` while the printer is being asked.
    sheet: Option<Result<Sheet, String>>,
    which: Which,
    range: String,
    /// Every page of those, only odd ones, or only even ones.
    subset: usize,
    opts: Options,
    can_duplex: bool,
    /// Sheet being shown, among those that will print.
    at: usize,
    tx: Sender<PrinterMsg>,
    rx: Receiver<PrinterMsg>,
}

enum After {
    Open(PathBuf),
    OpenDialog,
    Quit,
}

enum Dialog {
    Error(String),
    Password { path: PathBuf, insert: Option<usize>, buf: String, wrong: bool },
    Unsaved(After),
    Sign { strokes: Vec<Vec<[f32; 2]>>, drawing: bool },
    About,
    Keys,
    Link(String),
    Lock { a: String, b: String },
    /// Page numbers: wording, place, first number.
    Numbers { style: usize, place: usize, first: u32 },
}

enum Msg {
    Loaded { path: PathBuf, insert: Option<usize>, result: Result<Source, LoadError> },
    /// Pages sent, or `None` if cancelled.
    Printed(Result<Option<usize>, String>),
    Exported { locked: bool, result: Result<String, String> },
    Saved { path: PathBuf, edits: u64, whole: bool, result: Result<(), String> },
}

struct Tex {
    key: Key,
    tex: egui::TextureHandle,
    seen: u64,
}

#[derive(Default)]
struct Find {
    open: bool,
    focus: bool,
    query: String,
    /// (page uid, line, first char, last char)
    hits: Vec<(u64, usize, usize, usize)>,
    cur: usize,
    next_page: usize,
    jump: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Fit {
    Width,
    Page,
    Free,
}

/// Wheel scrolling in progress: the page is pulled toward `to` by a damped spring, so it
/// picks up speed, slides and settles instead of jumping.
struct Glide {
    pos: f32,
    to: f32,
    vel: f32,
    /// Roughly how long it takes to arrive, in seconds.
    time: f32,
}

impl Glide {
    /// One step of a critically damped spring. Returns false once it has arrived.
    fn step(&mut self, dt: f32) -> bool {
        let w = 2.0 / self.time;
        let x = w * dt;
        let k = 1.0 / (1.0 + x + 0.48 * x * x + 0.235 * x * x * x);
        let d = self.pos - self.to;
        let t = (self.vel + w * d) * dt;
        self.vel = (self.vel - w * t) * k;
        self.pos = self.to + (d + t) * k;
        if (self.pos - self.to).abs() < 0.4 && self.vel.abs() < 12.0 {
            self.pos = self.to;
            return false;
        }
        true
    }
}

pub struct App {
    /// Files opened lately, newest first.
    recent: Vec<PathBuf>,
    /// Page number being typed, and whether to put the cursor there.
    goto: String,
    goto_focus: bool,
    /// Bookmarks are shown instead of thumbnails.
    show_marks: bool,
    links: HashMap<(usize, usize), Arc<Vec<([f64; 4], LinkTo)>>>,
    /// The page is being dragged around by hand.
    panning: bool,
    /// What the highlighter does: 0 highlight, 1 underline, 2 strike out.
    ink: usize,
    glide: Option<Glide>,
    max_y: f32,
    /// Last copied object, and the text put on Windows' clipboard with it. If that text is
    /// still there when pasting, the object is what was copied last.
    clip: Option<(Obj, String)>,
    pastes: f32,
    doc: Option<Doc>,
    tool: Tool,
    colors: HashMap<Tool, [u8; 3]>,
    width: f32,
    size: f32,
    font: StdFont,
    zoom: f32,
    fit: Fit,
    offset: egui::Vec2,
    set_offset: Option<egui::Vec2>,
    scroll_to: Option<(usize, Option<[f32; 4]>)>,
    /// Page nearest the middle of the window, and the point there.
    cur: usize,
    center: [f32; 2],
    sel: BTreeSet<usize>,
    anchor: usize,
    pages_focused: bool,
    page_drag: bool,
    obj: Option<(u64, u64)>,
    drag: Drag,
    editing: Option<Editing>,
    text_sel: Option<(u64, [f32; 2], [f32; 2])>,
    moved: HashMap<u64, (u64, Arc<PageText>)>,
    /// Text of pages used lately, with when each was last needed.
    texts: HashMap<(usize, usize), (u64, Arc<PageText>)>,
    text_clock: u64,
    rex: Option<egui::TextureHandle>,
    fields: HashMap<(usize, usize), Arc<Vec<Field>>>,
    blank: Option<Arc<Source>>,
    render: Renderer,
    tex: HashMap<(u64, bool), Tex>,
    failed: std::collections::HashSet<Key>,
    pics: Pictures,
    find: Find,
    dialog: Option<Dialog>,
    preview: Option<Preview>,
    /// Printer, its settings and the fit used last, for next time.
    printed: Option<(String, Setup, Options)>,
    toast: Option<(String, f64)>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    working: Option<&'static str>,
    after_save: Option<After>,
    signature: Vec<Vec<[f32; 2]>>,
    /// Typed signature, its handwriting style, and whether typing was used last.
    signed: (String, usize, bool),
    mark: f32,
    next: u64,
    frame: u64,
    title: String,
    ctx: egui::Context,
}

/// Lines per wheel click from Windows' mouse settings (3 unless changed).
fn wheel_lines() -> f32 {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn SystemParametersInfoW(action: u32, param: u32, out: *mut std::ffi::c_void, flags: u32) -> i32;
        }
        const GET_WHEEL_LINES: u32 = 0x68;
        let mut n = 3u32;
        // SAFETY: this action writes one u32 to the pointer, which is valid for the call.
        let ok = unsafe { SystemParametersInfoW(GET_WHEEL_LINES, 0, (&raw mut n).cast(), 0) };
        if ok != 0 && n > 0 {
            // "One screen at a time" is reported as a huge number.
            return n.min(12) as f32;
        }
    }
    3.0
}

fn recent_file() -> Option<PathBuf> {
    let base = if cfg!(windows) { std::env::var_os("APPDATA").map(PathBuf::from) } else { std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")) };
    base.map(|b| b.join("PDF Editor").join("recent.txt"))
}

fn read_recent() -> Vec<PathBuf> {
    let text = recent_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    text.lines().filter(|l| !l.trim().is_empty()).take(10).map(PathBuf::from).collect()
}

/// Losing this list is harmless, so problems are ignored.
fn write_recent(v: &[PathBuf]) {
    let Some(f) = recent_file() else { return };
    if v.is_empty() {
        let _ = std::fs::remove_file(f);
        return;
    }
    let text: String = v.iter().filter_map(|p| p.to_str()).filter(|p| !p.contains('\n')).map(|p| format!("{p}\n")).collect();
    if let Some(dir) = f.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(f, text);
}

fn dist_to_rect(p: Pos2, r: Rect) -> f32 {
    r.distance_to_pos(p)
}

fn norm(a: [f32; 2], b: [f32; 2]) -> [f32; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, file: Option<PathBuf>) -> Self {
        let ctx = cc.egui_ctx.clone();
        paint::install_fonts(&ctx);
        ctx.options_mut(|o| {
            o.zoom_with_keyboard = false;
            // The toolkit's default crawls on tall pages. Ctrl+wheel zoom is scaled back to match.
            let speed = wheel_lines() * 55.0;
            o.input_options.scroll_zoom_speed *= 60.0 / speed;
            o.input_options.line_scroll_speed = speed;
        });
        ctx.all_styles_mut(|s| {
            s.visuals.selection.bg_fill = if s.visuals.dark_mode { ACCENT } else { Color32::from_rgb(190, 224, 228) };
            s.visuals.selection.stroke.color = if s.visuals.dark_mode { Color32::WHITE } else { Color32::from_rgb(8, 62, 70) };
            s.visuals.hyperlink_color = ACCENT;
            s.spacing.button_padding = vec2(9.0, 5.0);
            s.spacing.item_spacing = vec2(6.0, 6.0);
            s.interaction.tooltip_delay = 0.4;
        });
        let (tx, rx) = channel();
        let mut app = App {
            recent: read_recent(),
            goto: String::new(),
            goto_focus: false,
            show_marks: false,
            links: HashMap::new(),
            panning: false,
            ink: 0,
            glide: None,
            max_y: 0.0,
            clip: None,
            pastes: 0.0,
            doc: None,
            tool: Tool::Select,
            colors: HashMap::from([
                (Tool::Text, [20, 20, 20]),
                (Tool::Highlight, [255, 224, 60]),
                (Tool::Pen, [25, 60, 170]),
                (Tool::Line, [205, 40, 40]),
                (Tool::Arrow, [205, 40, 40]),
                (Tool::Box, [205, 40, 40]),
                (Tool::Check, [20, 20, 20]),
                (Tool::Cross, [20, 20, 20]),
                (Tool::Cover, [255, 255, 255]),
                (Tool::Sign, [20, 30, 90]),
            ]),
            width: 2.0,
            size: 12.0,
            font: StdFont::SANS,
            zoom: 1.0,
            fit: Fit::Width,
            offset: vec2(0.0, 0.0),
            set_offset: None,
            scroll_to: None,
            cur: 0,
            center: [0.0; 2],
            sel: BTreeSet::new(),
            anchor: 0,
            pages_focused: false,
            page_drag: false,
            obj: None,
            drag: Drag::None,
            editing: None,
            text_sel: None,
            moved: HashMap::new(),
            texts: HashMap::new(),
            text_clock: 0,
            rex: None,
            fields: HashMap::new(),
            blank: None,
            render: Renderer::new(ctx.clone()),
            tex: HashMap::new(),
            failed: Default::default(),
            pics: Pictures::default(),
            find: Find::default(),
            dialog: None,
            preview: None,
            printed: None,
            toast: None,
            tx,
            rx,
            working: None,
            after_save: None,
            signature: vec![],
            signed: (String::new(), 0, true),
            mark: 14.0,
            next: 1,
            frame: 0,
            title: String::new(),
            ctx,
        };
        if let Some(f) = file {
            app.load(f, None, None);
        }
        app
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    fn say(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), self.ctx.input(|i| i.time)));
    }

    // ---- files ----------------------------------------------------------------------

    fn load(&mut self, path: PathBuf, insert: Option<usize>, password: Option<String>) {
        if self.working.is_some() {
            return;
        }
        self.working = Some("Opening…");
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        crate::render::background(move || {
            let name = path.file_name().map_or("PDF".into(), |n| n.to_string_lossy().to_string());
            let result = match std::fs::read(&path) {
                Ok(b) => Source::load(name, b, password.as_deref()),
                Err(e) => Err(LoadError::Other(format!("{name} couldn't be opened.\n\n{e}"))),
            };
            let _ = tx.send(Msg::Loaded { path, insert, result });
            ctx.request_repaint();
        });
    }

    fn pages_of(&mut self, src: &Arc<Source>) -> Vec<PageState> {
        (0..src.pages.len())
            .map(|idx| PageState {
                uid: self.id(),
                src: src.clone(),
                idx,
                rot: 0,
                objs: vec![],
                edits: BTreeMap::new(),
                fields: BTreeMap::new(),
                rev: 0,
            })
            .collect()
    }

    fn receive(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            self.working = None;
            match m {
                Msg::Loaded { path, insert, result } => match result {
                    Ok(src) => {
                        let src = Arc::new(src);
                        let pages = self.pages_of(&src);
                        match insert {
                            Some(at) if self.doc.is_some() => {
                                let n = pages.len();
                                self.snap();
                                let d = self.doc.as_mut().unwrap();
                                let at = at.min(d.pages.len());
                                d.pages.splice(at..at, pages);
                                self.sel = (at..at + n).collect();
                                self.anchor = at;
                                self.scroll_to = Some((at, None));
                                self.find.hits.clear();
                                self.find.next_page = 0;
                                self.say(format!("Inserted {n} page{} from {}", if n == 1 { "" } else { "s" }, src.name));
                            }
                            _ => {
                                if src.signed {
                                    self.say("This PDF is digitally signed. Saving changes will invalidate that signature.");
                                } else if src.was_encrypted {
                                    self.say("This PDF is protected. Copies you save keep the same password.");
                                }
                                self.close();
                                self.recent.retain(|p| *p != path);
                                self.recent.insert(0, path.clone());
                                self.recent.truncate(10);
                                write_recent(&self.recent);
                                self.doc = Some(Doc {
                                    base: src,
                                    path: Some(path),
                                    pages,
                                    undo: vec![],
                                    redo: vec![],
                                    dirty: false,
                                    edits: 0,
                                    lock: Lock::Keep,
                                });
                            }
                        }
                    }
                    Err(LoadError::Password) => {
                        let wrong = matches!(self.dialog, Some(Dialog::Password { .. }));
                        self.dialog = Some(Dialog::Password { path, insert, buf: String::new(), wrong });
                        continue;
                    }
                    Err(LoadError::Other(e)) => {
                        self.dialog = Some(Dialog::Error(e));
                        continue;
                    }
                },
                Msg::Printed(r) => match r {
                    Ok(Some(n)) => self.say(format!("Sent {n} page{} to the printer", if n == 1 { "" } else { "s" })),
                    Ok(None) => {}
                    Err(e) => self.dialog = Some(Dialog::Error(e)),
                },
                Msg::Exported { locked, result } => match result {
                    Ok(s) if locked => self.say(format!("Exported {s}. Unlike the PDF, it isn't password-protected.")),
                    Ok(s) => self.say(format!("Exported {s}")),
                    Err(e) => self.dialog = Some(Dialog::Error(e)),
                },
                Msg::Saved { path, edits, whole, result } => match result {
                    Ok(()) => {
                        let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string());
                        self.say(format!("Saved {name}"));
                        if whole && let Some(d) = &mut self.doc {
                            d.dirty = d.edits != edits;
                            d.path = Some(path);
                        }
                        if let Some(a) = self.after_save.take() {
                            self.go(a);
                        }
                    }
                    Err(e) => {
                        self.after_save = None;
                        self.dialog = Some(Dialog::Error(e));
                    }
                },
            }
            if matches!(self.dialog, Some(Dialog::Password { .. })) {
                self.dialog = None;
            }
        }
    }

    fn close(&mut self) {
        self.doc = None;
        self.obj = None;
        self.editing = None;
        self.text_sel = None;
        self.drag = Drag::None;
        self.sel.clear();
        self.texts.clear();
        self.moved.clear();
        self.fields.clear();
        self.links.clear();
        self.show_marks = false;
        self.tex.clear();
        self.failed.clear();
        self.pics.clear();
        self.find = Find::default();
        self.cur = 0;
        self.fit = Fit::Width;
        self.set_offset = Some(vec2(0.0, 0.0));
    }

    fn write(&mut self, path: PathBuf, pages: Vec<PageState>, whole: bool) {
        let Some(d) = &self.doc else { return };
        if self.working.is_some() {
            return;
        }
        let (tx, ctx, base, edits, lock) = (self.tx.clone(), self.ctx.clone(), d.base.clone(), d.edits, d.lock.clone());
        self.working = Some("Saving…");
        crate::render::background(move || {
            let result = if whole { export_locked(Some(&base), &pages, &lock) } else { extract(&pages) }.and_then(|b| write_file(&path, &b));
            let _ = tx.send(Msg::Saved { path, edits, whole, result });
            ctx.request_repaint();
        });
    }

    fn save(&mut self, ask: bool) {
        self.commit();
        let Some(d) = &self.doc else { return };
        let pages = d.pages.clone();
        let path = match (&d.path, ask) {
            (Some(p), false) => p.clone(),
            (p, _) => {
                let stem = p.as_ref().and_then(|p| p.file_stem()).map_or("Document".into(), |s| s.to_string_lossy().to_string());
                let mut f = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).set_file_name(format!("{stem} edited.pdf"));
                if let Some(dir) = p.as_ref().and_then(|p| p.parent()) {
                    f = f.set_directory(dir);
                }
                let Some(p) = f.save_file() else {
                    self.after_save = None;
                    return;
                };
                p
            }
        };
        self.write(path, pages, true);
    }

    fn extract(&mut self) {
        self.commit();
        let picked = self.picked();
        let Some(d) = &self.doc else { return };
        let pages = picked.iter().filter_map(|i| d.pages.get(*i).cloned()).collect();
        let f = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).set_file_name("Extracted pages.pdf");
        if let Some(p) = f.save_file() {
            self.write(p, pages, false);
        }
    }

    /// Save as another kind of file: the whole document, or just `picked` pages.
    fn convert(&mut self, f: Format, picked: Option<Vec<usize>>) {
        self.commit();
        let Some(d) = &self.doc else { return };
        if self.working.is_some() {
            return;
        }
        let pages: Vec<PageState> = match &picked {
            Some(v) => v.iter().filter_map(|i| d.pages.get(*i).cloned()).collect(),
            None => d.pages.clone(),
        };
        let numbers: Vec<usize> = picked.unwrap_or_else(|| (0..d.pages.len()).collect());
        let locked = pages.iter().any(|p| p.src.was_encrypted);
        let stem = d.path.as_ref().and_then(|p| p.file_stem()).map_or("Document".into(), |s| s.to_string_lossy().to_string());
        let (_, label, ext) = *Format::ALL.iter().find(|x| x.0 == f).unwrap();
        let mut dlg = rfd::FileDialog::new().add_filter(label, &[ext]).set_file_name(format!("{stem}.{ext}"));
        if let Some(dir) = d.path.as_ref().and_then(|p| p.parent()) {
            dlg = dlg.set_directory(dir);
        }
        let Some(path) = dlg.save_file() else { return };
        self.working = Some("Exporting…");
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        crate::render::background(move || {
            let work = || -> Result<String, String> {
                let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string());
                if !f.picture() {
                    write_file(&path, &convert::document(&pages, f)?)?;
                    return Ok(name);
                }
                if let [p] = &pages[..] {
                    write_file(&path, &convert::picture(p, f)?)?;
                    return Ok(name);
                }
                // Several pictures go into a folder of their own.
                let stem = path.file_stem().map_or("Pages".into(), |s| s.to_string_lossy().to_string());
                let mut dir = path.with_file_name(format!("{stem} pages"));
                for n in 2.. {
                    match std::fs::create_dir(&dir) {
                        Ok(()) => break,
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => dir = path.with_file_name(format!("{stem} pages {n}")),
                        Err(e) => return Err(format!("The folder for the pictures couldn't be created.\n\n{e}")),
                    }
                }
                let width = numbers.iter().max().map_or(1, |n| (n + 1).to_string().len());
                for (p, n) in pages.iter().zip(&numbers) {
                    write_file(&dir.join(format!("{stem} {:0width$}.{ext}", n + 1)), &convert::picture(p, f)?)?;
                }
                Ok(format!("{} pictures in the folder {}", pages.len(), dir.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string())))
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| Err("Something in this PDF couldn't be converted.".into()));
            let _ = tx.send(Msg::Exported { locked, result });
            ctx.request_repaint();
        });
    }

    /// Open the print window.
    fn print(&mut self) {
        self.commit();
        if self.doc.is_none() || self.working.is_some() || self.preview.is_some() {
            return;
        }
        let (tx, rx) = channel();
        // Printers on a network can take a while to answer.
        let (t, c) = (tx.clone(), self.ctx.clone());
        crate::render::background(move || {
            let (list, default) = print::printers();
            let _ = t.send(PrinterMsg::List(list, default));
            c.request_repaint();
        });
        self.preview = Some(Preview {
            printers: None,
            name: String::new(),
            setup: vec![],
            sheet: None,
            which: if self.sel.len() > 1 { Which::Selected } else { Which::All },
            range: String::new(),
            subset: 0,
            opts: self.printed.as_ref().map_or(Options { copies: 1, fit: PaperFit::Shrink, sides: Sides::One, up: 1, gray: false }, |p| Options { copies: 1, ..p.2 }),
            can_duplex: false,
            at: 0,
            tx,
            rx,
        });
    }

    fn ask_printer(&self, v: &mut Preview) {
        v.sheet = None;
        let (tx, c, name, setup) = (v.tx.clone(), self.ctx.clone(), v.name.clone(), v.setup.clone());
        crate::render::background(move || {
            let r = print::sheet(&name, &setup);
            let _ = tx.send(PrinterMsg::Sheet(name, r));
            c.request_repaint();
        });
    }

    fn send_to_printer(&mut self, v: &Preview, which: &[usize]) {
        let Some(d) = &self.doc else { return };
        let pages: Vec<PageState> = which.iter().filter_map(|i| d.pages.get(*i).cloned()).collect();
        let title = d.path.as_ref().and_then(|p| p.file_name()).map_or(d.base.name.clone(), |n| n.to_string_lossy().to_string());
        self.printed = Some((v.name.clone(), v.setup.clone(), v.opts));
        self.working = Some("Printing…");
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let (name, setup, o) = (v.name.clone(), v.setup.clone(), v.opts);
        crate::render::background(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| print::run(&name, &setup, o, &title, &pages)))
                .unwrap_or_else(|_| Err("Something in this PDF couldn't be printed.".into()));
            let _ = tx.send(Msg::Printed(r.map(|sent| sent.then_some(pages.len() * o.copies as usize))));
            ctx.request_repaint();
        });
    }

    fn print_window(&mut self, ctx: &egui::Context, jobs: &mut Vec<Job>) {
        let Some(mut v) = self.preview.take() else { return };
        let Some(pages) = self.doc.as_ref().map(|d| d.pages.clone()) else { return };
        while let Ok(m) = v.rx.try_recv() {
            match m {
                PrinterMsg::List(list, default) => {
                    let last = self.printed.clone().filter(|p| list.contains(&p.0));
                    v.name = last.as_ref().map(|p| p.0.clone()).or(default.filter(|d| list.contains(d))).or(list.first().cloned()).unwrap_or_default();
                    v.setup = last.map_or(vec![], |p| p.1);
                    v.printers = Some(list);
                    if !v.name.is_empty() {
                        self.ask_printer(&mut v);
                    }
                }
                // An answer for a printer that was switched away from is of no use.
                PrinterMsg::Sheet(name, r) if name == v.name => {
                    v.sheet = Some(r.map(|p| {
                        // Start from how the printer is normally set up.
                        if v.setup.is_empty() {
                            v.opts.sides = p.sides;
                        }
                        v.setup = p.setup;
                        v.can_duplex = p.can_duplex;
                        if !p.can_duplex {
                            v.opts.sides = Sides::One;
                        }
                        p.sheet
                    }));
                }
                PrinterMsg::Sheet(..) => {}
            }
        }
        let which: Option<Vec<usize>> = match v.which {
            Which::All => Some((0..pages.len()).collect()),
            Which::Selected => Some(self.sel.iter().copied().filter(|i| *i < pages.len()).collect()),
            Which::Range => print::parse_range(&v.range, pages.len()),
        };
        let mut list = which.clone().unwrap_or_default();
        if v.subset > 0 {
            list.retain(|i| i % 2 == v.subset - 1);
        }
        let o = v.opts;
        let sides: Vec<&[usize]> = list.chunks(o.up).collect();
        let two = o.sides != Sides::One;
        let count = if two { sides.len().div_ceil(2) } else { sides.len() };
        v.at = v.at.min(count.saturating_sub(1));
        let ready = matches!(v.sheet, Some(Ok(_))) && !list.is_empty();
        let (mut close, mut go, mut props, mut switch) = (false, false, false, None);
        let full = ctx.content_rect().size();
        let size = vec2((full.x - 70.0).clamp(560.0, 1050.0), (full.y - 70.0).clamp(380.0, 900.0));
        // Asked first, because an open list closes itself on Esc while it is drawn.
        let popup = egui::Popup::is_any_open(ctx);
        egui::Modal::new(egui::Id::unique("print")).show(ctx, |ui| {
            ui.set_min_size(size);
            ui.set_max_size(size);
            let all = Rect::from_min_size(ui.min_rect().min, size);
            let left = Rect::from_min_size(all.min, vec2(250.0, size.y));
            let right = Rect::from_min_max(pos2(left.max.x + 16.0, all.min.y), all.max);

            ui.scope_builder(egui::UiBuilder::new().max_rect(left).layout(egui::Layout::top_down(Align::Min)), |ui| {
                ui.spacing_mut().item_spacing.y = 7.0;
                ui.heading("Print");
                ui.add_space(4.0);
                ui.label("Printer");
                match &v.printers {
                    None => {
                        ui.spinner();
                    }
                    Some(l) if l.is_empty() => {
                        ui.colored_label(ui.visuals().error_fg_color, "No printer is set up on this computer. Add one in Windows Settings, then try again.");
                    }
                    Some(l) => {
                        egui::ComboBox::from_id_salt("printer").width(240.0).truncate().selected_text(&v.name).show_ui(ui, |ui| {
                            for n in l {
                                if ui.selectable_label(*n == v.name, n).clicked() && *n != v.name {
                                    switch = Some(n.clone());
                                }
                            }
                        });
                        props = ui.add_enabled(matches!(v.sheet, Some(Ok(_))), egui::Button::new("Printer settings…")).on_hover_text("Paper size, tray, color, double-sided and so on").clicked();
                    }
                }
                ui.add_space(8.0);
                ui.label("Pages");
                ui.radio_value(&mut v.which, Which::All, format!("All {}", pages.len()));
                if !self.sel.is_empty() {
                    ui.radio_value(&mut v.which, Which::Selected, format!("Selected in the page list ({})", self.sel.len()));
                }
                ui.horizontal(|ui| {
                    ui.radio_value(&mut v.which, Which::Range, "Only");
                    let r = ui.add(egui::TextEdit::singleline(&mut v.range).hint_text("1-3, 5").desired_width(130.0));
                    if r.gained_focus() || r.changed() {
                        v.which = Which::Range;
                    }
                });
                if which.is_none() && !v.range.trim().is_empty() {
                    ui.colored_label(ui.visuals().error_fg_color, format!("Enter pages from 1 to {}, like 1-3, 5.", pages.len()));
                }
                let combo = |ui: &mut egui::Ui, id: &str, now: &mut usize, names: &[(usize, &str)]| {
                    let text = names.iter().find(|n| n.0 == *now).map_or("", |n| n.1);
                    egui::ComboBox::from_id_salt(id).width(130.0).selected_text(text).show_ui(ui, |ui| {
                        for (k, n) in names {
                            ui.selectable_value(now, *k, *n);
                        }
                    });
                };
                ui.add_space(6.0);
                egui::Grid::new("print options").num_columns(2).spacing(vec2(10.0, 8.0)).show(ui, |ui| {
                    ui.label("Odd or even");
                    combo(ui, "subset", &mut v.subset, &[(0, "All pages"), (1, "Odd pages only"), (2, "Even pages only")]);
                    ui.end_row();
                    ui.label("Copies");
                    ui.add(egui::DragValue::new(&mut v.opts.copies).range(1..=999).speed(0.1));
                    ui.end_row();
                    ui.label("Per side");
                    combo(ui, "up", &mut v.opts.up, &[(1, "1 page"), (2, "2 pages"), (4, "4 pages")]);
                    ui.end_row();
                    ui.label("Color");
                    let mut g = v.opts.gray as usize;
                    combo(ui, "gray", &mut g, &[(0, "Color"), (1, "Black and white")]);
                    v.opts.gray = g == 1;
                    ui.end_row();
                    ui.label("Size");
                    let fits = [PaperFit::Shrink, PaperFit::Fill, PaperFit::Actual];
                    let mut f = fits.iter().position(|f| *f == v.opts.fit).unwrap_or(0);
                    combo(ui, "fit", &mut f, &[(0, "Shrink to fit"), (1, "Fill the paper"), (2, "Real size")]);
                    v.opts.fit = fits[f];
                    ui.end_row();
                });
                ui.add_space(6.0);
                ui.label("Two-sided");
                ui.add_enabled_ui(v.can_duplex, |ui| {
                    ui.radio_value(&mut v.opts.sides, Sides::One, "One side only");
                    ui.radio_value(&mut v.opts.sides, Sides::Long, "Both sides, flip on long edge");
                    ui.radio_value(&mut v.opts.sides, Sides::Short, "Both sides, flip on short edge");
                });
                if matches!(v.sheet, Some(Ok(_))) && !v.can_duplex {
                    ui.weak("This printer can't flip paper itself. Print the odd pages, put the stack back in, then print the even pages.");
                }
                ui.with_layout(egui::Layout::bottom_up(Align::Min), |ui| {
                    ui.horizontal(|ui| {
                        let b = egui::Button::new(RichText::new("Print").color(Color32::WHITE)).fill(ACCENT).min_size(vec2(90.0, 30.0));
                        go = ui.add_enabled(ready, b).clicked();
                        close = ui.add(egui::Button::new("Cancel").min_size(vec2(80.0, 30.0))).clicked();
                    });
                    let sheets = count * v.opts.copies as usize;
                    if ready {
                        ui.weak(format!("{sheets} sheet{} of paper", if sheets == 1 { "" } else { "s" }));
                    }
                });
            });

            ui.painter().rect_filled(right, 4.0, if ui.visuals().dark_mode { Color32::from_gray(38) } else { Color32::from_rgb(214, 217, 219) });
            let bar = Rect::from_min_max(pos2(right.min.x, right.max.y - 36.0), right.max);
            let room = Rect::from_min_max(right.min, pos2(right.max.x, bar.min.y)).shrink(16.0);
            let note = |ui: &egui::Ui, s: &str| {
                let g = ui.painter().layout(s.into(), FontId::proportional(14.0), ui.visuals().text_color(), room.width() * 0.8);
                ui.painter().galley(room.center() - g.size() / 2.0, g, Color32::PLACEHOLDER);
            };
            let of = |k: usize| sides.get(k).map(|s| s.iter().filter_map(|i| pages.get(*i)).collect::<Vec<_>>());
            let shown = of(if two { v.at * 2 } else { v.at });
            match (&v.sheet, shown) {
                (Some(Err(e)), _) => note(ui, e),
                (Some(Ok(s)), Some(p)) => {
                    let back = two.then(|| of(v.at * 2 + 1).unwrap_or_default());
                    self.draw_sheet(ui, &p, back.as_deref(), *s, o, room, jobs);
                    let inches = |i: usize| format!("{:.2}", s.paper[i] as f64 / s.dpi[i]).trim_end_matches('0').trim_end_matches('.').to_string();
                    let mut t = format!("Paper {} × {} in", inches(0), inches(1));
                    let (turn, spots) = print::side(&[p[0].size()], *s, o.fit, o.up);
                    let fit = spots[0].fit;
                    if (fit - 1.0).abs() > 0.005 {
                        t += &format!(", page at {:.0}%", fit * 100.0);
                    }
                    if two {
                        t += if print::beside(*s, o.sides, turn) { ". Turns like a book." } else { ". Turns like a notepad." };
                    }
                    ui.painter().text(bar.left_center() + vec2(14.0, 0.0), Align2::LEFT_CENTER, t, FontId::proportional(12.5), ui.visuals().text_color());
                }
                (_, None) => note(ui, "Choose at least one page to print."),
                (None, _) if v.printers.as_ref().is_some_and(|l| l.is_empty()) => note(ui, "No preview without a printer."),
                (None, _) => note(ui, "Asking the printer…"),
            }
            ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::right_to_left(Align::Center)), |ui| {
                if ui.add_enabled(v.at + 1 < count, egui::Button::new("Next")).clicked() {
                    v.at += 1;
                }
                ui.label(format!("Sheet {} of {count}", (v.at + 1).min(count)));
                if ui.add_enabled(v.at > 0, egui::Button::new("Previous")).clicked() {
                    v.at -= 1;
                }
            });

            let typing = ui.ctx().egui_wants_keyboard_input();
            let (back, on) = ui.input(|i| {
                let over = i.pointer.hover_pos().is_some_and(|q| right.contains(q));
                // One wheel click, one page.
                let wheel: f32 = i.events.iter().map(|e| if let egui::Event::MouseWheel { delta, .. } = e { delta.y } else { 0.0 }).sum();
                let key = |k| !typing && i.key_pressed(k);
                (
                    (over && wheel > 0.0) || key(K::PageUp) || key(K::ArrowLeft) || key(K::ArrowUp),
                    (over && wheel < 0.0) || key(K::PageDown) || key(K::ArrowRight) || key(K::ArrowDown),
                )
            });
            if on && v.at + 1 < count {
                v.at += 1;
            } else if back && v.at > 0 {
                v.at -= 1;
            }
            close |= ui.input(|i| i.key_pressed(K::Escape)) && !popup;
            go |= ready && ui.input(|i| i.key_pressed(K::Enter)) && !popup && !close;
        });
        if let Some(n) = switch {
            v.name = n;
            v.setup.clear();
            self.ask_printer(&mut v);
        }
        if props && let Some((setup, copies)) = print::settings(&v.name, &v.setup) {
            // Take over two-sided choices made there.
            v.setup = setup;
            v.opts.sides = print::sheet(&v.name, &v.setup).map_or(v.opts.sides, |p| p.sides);
            if copies > 1 {
                v.opts.copies = copies;
            }
            self.ask_printer(&mut v);
        }
        if go {
            self.send_to_printer(&v, &list);
        } else if !close {
            self.preview = Some(v);
        }
        if go || close {
            ctx.request_repaint();
        }
    }

    /// A sheet of paper as it will come out, turned so its front is upright. With a back, both
    /// sides are shown as they appear when the sheet is turned over on the chosen edge.
    fn draw_sheet(&mut self, ui: &mut egui::Ui, front: &[&PageState], back: Option<&[&PageState]>, s: Sheet, o: Options, room: Rect, jobs: &mut Vec<Job>) {
        let sizes = |v: &[&PageState]| v.iter().map(|p| p.size()).collect::<Vec<_>>();
        let (turn, _) = print::side(&sizes(front), s, o.fit, o.up);
        let pt = |v: i32, i: usize| (v as f64 / s.dpi[i] * 72.0) as f32;
        let (pw, ph) = (pt(s.paper[0], 0), pt(s.paper[1], 1));
        let (sw, sh) = if turn { (ph, pw) } else { (pw, ph) };
        let Some(back) = back else {
            let k = (room.width() / sw).min(room.height() / sh);
            return self.draw_side(ui, front, s, o, turn, Rect::from_center_size(room.center(), vec2(sw, sh) * k), jobs);
        };
        let beside = print::beside(s, o.sides, turn);
        let (gap, cap) = (30.0, 20.0);
        let ink = ui.visuals().text_color();
        let label = |ui: &egui::Ui, at: Pos2, a: Align2, t: &str| {
            ui.painter().text(at, a, t, FontId::proportional(12.5), ink);
        };
        let (a, b);
        if beside {
            let k = ((room.width() - gap) / (2.0 * sw)).min((room.height() - cap) / sh);
            let size = vec2(sw, sh) * k;
            let c = room.center() + vec2(0.0, cap / 2.0);
            a = Rect::from_center_size(c - vec2((size.x + gap) / 2.0, 0.0), size);
            b = Rect::from_center_size(c + vec2((size.x + gap) / 2.0, 0.0), size);
            label(ui, a.center_top() - vec2(0.0, 5.0), Align2::CENTER_BOTTOM, "Front");
            label(ui, b.center_top() - vec2(0.0, 5.0), Align2::CENTER_BOTTOM, "Back");
        } else {
            let k = ((room.height() - gap) / (2.0 * sh)).min((room.width() - 2.0 * 56.0) / sw);
            let size = vec2(sw, sh) * k;
            a = Rect::from_center_size(room.center() - vec2(0.0, (size.y + gap) / 2.0), size);
            b = Rect::from_center_size(room.center() + vec2(0.0, (size.y + gap) / 2.0), size);
            label(ui, a.left_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, "Front");
            label(ui, b.left_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, "Back");
        }
        self.draw_side(ui, front, s, o, turn, a, jobs);
        self.draw_side(ui, back, s, o, turn, b, jobs);
        if back.is_empty() {
            ui.painter().text(b.center(), Align2::CENTER_CENTER, "Blank", FontId::proportional(13.0), Color32::from_gray(150));
        }
        // The edge the paper turns on.
        let (p, q) = if beside {
            let x = (a.max.x + b.min.x) / 2.0;
            (pos2(x, a.min.y - 8.0), pos2(x, a.max.y + 8.0))
        } else {
            let y = (a.max.y + b.min.y) / 2.0;
            (pos2(a.min.x - 8.0, y), pos2(a.max.x + 8.0, y))
        };
        ui.painter().extend(Shape::dashed_line(&[p, q], Stroke::new(1.5, ACCENT), 7.0, 5.0));
    }

    /// One side of a sheet drawn into `paper`; `turn` says how the sheet is held.
    fn draw_side(&mut self, ui: &mut egui::Ui, pages: &[&PageState], s: Sheet, o: Options, turn: bool, paper: Rect, jobs: &mut Vec<Job>) {
        let sizes: Vec<_> = pages.iter().map(|p| p.size()).collect();
        let (_, spots) = print::side(&sizes, s, o.fit, o.up);
        // In points along the sheet as the printer sees it, then as it is held.
        let pt = |v: i32, i: usize| (v as f64 / s.dpi[i] * 72.0) as f32;
        let ph = pt(s.paper[1], 1);
        let k = paper.width() / if turn { ph } else { pt(s.paper[0], 0) };
        let on = |x: i32, y: i32, w: i32, h: i32| {
            let (x, y, w, h) = (pt(x, 0), pt(y, 1), pt(w, 0), pt(h, 1));
            let r = if turn { [ph - y - h, x, h, w] } else { [x, y, w, h] };
            Rect::from_min_size(paper.min + vec2(r[0], r[1]) * k, vec2(r[2], r[3]) * k)
        };
        let (ox, oy) = (s.offset[0], s.offset[1]);
        ui.painter().rect_filled(paper.translate(vec2(0.0, 2.0)).expand(1.5), 1.0, Color32::from_black_alpha(50));
        ui.painter().rect_filled(paper, 0.0, Color32::WHITE);
        let clip = ui.clip_rect();
        // Whatever is outside the printable area won't come out, so don't show it.
        ui.set_clip_rect(on(ox, oy, s.area[0], s.area[1]).intersect(clip));
        for (p, at) in pages.iter().zip(&spots) {
            // A copy with its own identity keeps this picture apart from the main window's.
            let mut copy = (*p).clone();
            copy.uid |= PRINT | if o.gray { GRAY } else { 0 };
            copy.rot += if turn { 90 } else { 0 } - if at.turn { 90 } else { 0 };
            for x in &mut copy.objs {
                if matches!(x.kind, Kind::Redact) {
                    (x.kind, x.color) = (Kind::Box { filled: true }, [0; 3]);
                }
                if o.gray {
                    let mut c = [x.color[0], x.color[1], x.color[2], 255];
                    print::to_gray(&mut c);
                    x.color = [c[0], c[1], c[2]];
                    if let Kind::Image(i) = &x.kind {
                        x.kind = Kind::Image(self.pics.gray(i));
                    }
                }
            }
            let r = on(ox + at.x, oy + at.y, at.w, at.h);
            self.draw_page(ui, &copy, r, r.width() / copy.size().0 as f32, false, jobs);
        }
        ui.set_clip_rect(clip);
    }

    fn recent_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_max_width(420.0);
        for p in self.recent.clone() {
            let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string());
            if ui.add(egui::Button::new(name).truncate()).on_hover_text(p.display().to_string()).clicked() {
                self.open_recent(p);
            }
        }
        ui.separator();
        if ui.button("Clear this list").clicked() {
            self.recent.clear();
            write_recent(&[]);
        }
    }

    fn open_recent(&mut self, p: PathBuf) {
        if p.exists() {
            self.guard(After::Open(p));
        } else {
            self.recent.retain(|q| *q != p);
            write_recent(&self.recent);
            self.say("That file was moved or deleted.");
        }
    }

    fn page_links(&mut self, src: &Arc<Source>, idx: usize) -> Arc<Vec<([f64; 4], LinkTo)>> {
        self.links.entry((Arc::as_ptr(src) as usize, idx)).or_insert_with(|| Arc::new(src.links(idx))).clone()
    }

    /// Show the page that was number `idx` in `src`, wherever it is now.
    fn go_to(&mut self, src: &Arc<Source>, idx: usize) {
        match self.doc.as_ref().and_then(|d| d.pages.iter().position(|p| p.idx == idx && Arc::ptr_eq(&p.src, src))) {
            Some(i) => self.scroll_to = Some((i, None)),
            None => self.say("That page is no longer in this document."),
        }
    }

    fn bookmarks(&mut self, ui: &mut egui::Ui) {
        let Some(base) = self.doc.as_ref().map(|d| d.base.clone()) else { return };
        // The last bookmark at or before the page on screen.
        let here = self.doc.as_ref().and_then(|d| d.pages.get(self.cur)).filter(|p| Arc::ptr_eq(&p.src, &base)).map(|p| p.idx);
        let now = here.and_then(|h| base.outline.iter().rposition(|m| m.page.is_some_and(|p| p <= h)));
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 22.0, base.outline.len(), |ui, rows| {
            for i in rows {
                let m = &base.outline[i];
                ui.horizontal(|ui| {
                    ui.set_height(16.0);
                    ui.add_space(m.level as f32 * 12.0);
                    let title = if m.title.is_empty() { "Untitled" } else { &m.title };
                    let b = egui::Button::selectable(now == Some(i), title).truncate();
                    if ui.add_enabled(m.page.is_some(), b).on_hover_text(title).clicked() && let Some(p) = m.page {
                        self.commit();
                        self.go_to(&base, p);
                    }
                });
            }
        });
    }

    fn number_pages(&mut self, style: usize, place: usize, first: u32) {
        let picked: Vec<usize> = if self.sel.len() > 1 { self.sel.iter().copied().collect() } else { (0..self.doc.as_ref().map_or(0, |d| d.pages.len())).collect() };
        let last = first as usize + picked.len() - 1;
        self.snap();
        for (k, i) in picked.iter().enumerate() {
            let Some((uid, (w, h))) = self.doc.as_ref().and_then(|d| d.pages.get(*i)).map(|p| (p.uid, p.size())) else { continue };
            let n = first as usize + k;
            let text = match style {
                0 => format!("{n}"),
                1 => format!("Page {n}"),
                _ => format!("Page {n} of {last}"),
            };
            let size = 10.0;
            let tw = StdFont::SANS.width(&text) as f32 * size;
            let x = match place % 3 {
                0 => 36.0,
                1 => (w as f32 - tw) / 2.0,
                _ => w as f32 - tw - 36.0,
            };
            let y = if place < 3 { h as f32 - 38.0 } else { 26.0 };
            self.add_obj(uid, Kind::Text { text, size, font: StdFont::SANS }, [x, y, x, y], [40; 3], 0.0);
        }
        self.say(format!("Numbered {} pages. Ctrl+Z takes them off again.", picked.len()));
    }

    fn export_menu(&mut self, ui: &mut egui::Ui, picked: Option<Vec<usize>>) {
        for (f, label, _) in Format::ALL {
            if ui.button(label).clicked() {
                self.convert(f, picked.clone());
            }
        }
    }

    fn guard(&mut self, a: After) {
        self.commit();
        if self.doc.as_ref().is_some_and(|d| d.dirty) {
            self.dialog = Some(Dialog::Unsaved(a));
        } else {
            self.go(a);
        }
    }

    fn go(&mut self, a: After) {
        match a {
            After::Open(p) => self.load(p, None, None),
            After::OpenDialog => {
                if let Some(p) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
                    self.load(p, None, None);
                }
            }
            After::Quit => {
                if let Some(d) = &mut self.doc {
                    d.dirty = false;
                }
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn insert_pdf(&mut self) {
        let at = self.sel.last().copied().unwrap_or(self.cur) + 1;
        if let Some(p) = rfd::FileDialog::new().add_filter("PDF", &["pdf"]).pick_file() {
            self.load(p, Some(at), None);
        }
    }

    // ---- editing --------------------------------------------------------------------

    /// Remember the current state before changing it.
    fn snap(&mut self) {
        if let Some(d) = &mut self.doc {
            d.undo.push(d.pages.clone());
            if d.undo.len() > 200 {
                d.undo.remove(0);
            }
            d.redo.clear();
            d.dirty = true;
            d.edits += 1;
        }
    }

    fn undo(&mut self, redo: bool) {
        self.commit();
        let Some(d) = &mut self.doc else { return };
        let (from, to) = if redo { (&mut d.redo, &mut d.undo) } else { (&mut d.undo, &mut d.redo) };
        if let Some(p) = from.pop() {
            to.push(std::mem::replace(&mut d.pages, p));
            d.dirty = true;
            d.edits += 1;
            self.obj = None;
            let n = d.pages.len();
            self.sel.retain(|i| *i < n);
            self.find.hits.clear();
            self.find.next_page = 0;
        }
    }

    fn page_mut(&mut self, uid: u64) -> Option<&mut PageState> {
        self.doc.as_mut()?.pages.iter_mut().find(|p| p.uid == uid)
    }

    fn page(&self, uid: u64) -> Option<&PageState> {
        self.doc.as_ref()?.pages.iter().find(|p| p.uid == uid)
    }

    fn obj_mut(&mut self, uid: u64, id: u64) -> Option<&mut Obj> {
        self.page_mut(uid)?.objs.iter_mut().find(|o| o.id == id)
    }

    fn add_obj(&mut self, uid: u64, kind: Kind, rect: [f32; 4], color: [u8; 3], width: f32) -> u64 {
        let id = self.id();
        let rot = self.page(uid).map_or(0, |p| p.total_rot());
        let mut o = Obj { id, rot, rect, kind, color, width };
        o.refit();
        if let Some(p) = self.page_mut(uid) {
            p.objs.push(o);
        }
        id
    }

    fn color(&self, t: Tool) -> [u8; 3] {
        self.colors.get(&t).copied().unwrap_or([0, 0, 0])
    }

    fn text(&mut self, src: &Arc<Source>, idx: usize) -> Arc<PageText> {
        self.text_clock += 1;
        let now = self.text_clock;
        // Searching a long document reads every page; keeping them all could take a gigabyte.
        if self.texts.len() >= 96 {
            self.texts.retain(|_, t| t.0 + 48 > now);
        }
        let t = self.texts.entry((Arc::as_ptr(src) as usize, idx)).or_insert_with(|| (now, Arc::new(src.text(idx))));
        t.0 = now;
        t.1.clone()
    }

    /// Text of a page with moved lines where they are now.
    fn page_text(&mut self, p: &PageState) -> Arc<PageText> {
        let t = self.text(&p.src, p.idx);
        if p.edits.values().all(|e| e.offset == [0.0; 2]) {
            return t;
        }
        if let Some((rev, m)) = self.moved.get(&p.uid)
            && *rev == p.rev
        {
            return m.clone();
        }
        let mut m = (*t).clone();
        for (i, e) in &p.edits {
            if let Some(l) = m.lines.get_mut(*i) {
                l.m = l.m.then(M([1.0, 0.0, 0.0, 1.0, e.offset[0], e.offset[1]]));
            }
        }
        let m = Arc::new(m);
        self.moved.insert(p.uid, (p.rev, m.clone()));
        m
    }

    fn form(&mut self, src: &Arc<Source>, idx: usize) -> Arc<Vec<Field>> {
        self.fields.entry((Arc::as_ptr(src) as usize, idx)).or_insert_with(|| Arc::new(src.fields(idx))).clone()
    }

    /// Finish whatever is being typed.
    fn commit(&mut self) {
        let Some(e) = self.editing.take() else { return };
        self.ctx.request_repaint();
        match e.target {
            Target::Obj(id) => {
                let empty = e.buf.trim().is_empty();
                let new = e.before.is_empty();
                if empty {
                    if !new {
                        self.snap();
                    }
                    if let Some(p) = self.page_mut(e.uid) {
                        p.objs.retain(|o| o.id != id);
                    }
                    self.obj = None;
                } else if e.buf != e.before {
                    // For new text the empty object isn't in history yet either.
                    if new {
                        let o = self.page_mut(e.uid).and_then(|p| {
                            let i = p.objs.iter().position(|o| o.id == id)?;
                            Some(p.objs.remove(i))
                        });
                        self.snap();
                        if let (Some(o), Some(p)) = (o, self.page_mut(e.uid)) {
                            p.objs.push(o);
                        }
                    } else {
                        self.snap();
                    }
                    if let Some(o) = self.obj_mut(e.uid, id) {
                        if let Kind::Text { text, .. } = &mut o.kind {
                            *text = e.buf;
                        }
                        o.refit();
                    }
                }
            }
            Target::Line(i) => {
                let Some(p) = self.page(e.uid).cloned() else { return };
                let t = self.page_text(&p);
                let Some(l) = t.lines.get(i) else { return };
                let buf = e.buf.replace('\n', " ");
                let was = p.edits.get(&i).map_or([0.0; 2], |w| w.offset);
                let offset = [was[0] + e.shift[0], was[1] + e.shift[1]];
                let edit = TextEdit { text: buf, scale: e.scale, color: e.color, offset };
                let unchanged = edit.text == l.text && edit.scale == 1.0 && edit.color.is_none() && offset == [0.0; 2];
                if (unchanged && !p.edits.contains_key(&i)) || p.edits.get(&i) == Some(&edit) {
                    return;
                }
                self.snap();
                let rev = self.id();
                if let Some(p) = self.page_mut(e.uid) {
                    p.rev = rev;
                    if unchanged {
                        p.edits.remove(&i);
                    } else {
                        p.edits.insert(i, edit);
                    }
                }
                self.find.next_page = 0;
                self.find.hits.clear();
            }
            Target::Field(f) => {
                if e.buf != e.before {
                    self.set_field(e.uid, &f.0, e.buf);
                }
            }
        }
    }

    fn set_field(&mut self, uid: u64, f: &Field, value: String) {
        let Some(p) = self.page(uid).cloned() else { return };
        let all = self.form(&p.src, p.idx);
        self.snap();
        let rev = self.id();
        if let Some(p) = self.page_mut(uid) {
            p.rev = rev;
            if f.kind == FieldKind::Radio && value != "Off" {
                for o in all.iter().filter(|o| o.parent == f.parent && o.widget != f.widget) {
                    p.fields.insert(o.widget, "Off".into());
                }
            }
            p.fields.insert(f.widget, value);
        }
    }

    fn edit_line(&mut self, p: &PageState, i: usize, original: &str) {
        let e = p.edits.get(&i);
        let buf = e.map_or(original.to_string(), |e| e.text.clone());
        self.editing = Some(Editing {
            uid: p.uid,
            target: Target::Line(i),
            before: buf.clone(),
            buf,
            fresh: true,
            scale: e.map_or(1.0, |e| e.scale),
            color: e.and_then(|e| e.color),
            shift: [0.0; 2],
        });
    }

    /// Move the line being edited by a distance on the page as shown.
    fn shift_line(&mut self, p: &PageState, dx: f32, dy: f32) {
        let m = p.to_user();
        let (a, b) = (m.at(0.0, 0.0), m.at(dx as f64, dy as f64));
        if let Some(e) = &mut self.editing {
            e.shift[0] += b.0 - a.0;
            e.shift[1] += b.1 - a.1;
        }
    }

    fn edit_obj(&mut self, uid: u64, id: u64) {
        if let Some(Obj { kind: Kind::Text { text, .. }, .. }) = self.obj_mut(uid, id) {
            let t = text.clone();
            self.editing =
                Some(Editing { uid, target: Target::Obj(id), buf: t.clone(), before: t, fresh: true, scale: 1.0, color: None, shift: [0.0; 2] });
        }
    }

    fn delete_obj(&mut self) {
        if let Some((uid, id)) = self.obj.take() {
            self.snap();
            if let Some(p) = self.page_mut(uid) {
                p.objs.retain(|o| o.id != id);
            }
        }
    }

    fn picked(&self) -> Vec<usize> {
        if self.sel.is_empty() { vec![self.cur] } else { self.sel.iter().copied().collect() }
    }

    fn rotate(&mut self, by: i32) {
        self.commit();
        self.snap();
        for i in self.picked() {
            if let Some(p) = self.doc.as_mut().and_then(|d| d.pages.get_mut(i)) {
                p.rot = (p.rot + by).rem_euclid(360);
            }
        }
        self.scroll_to = Some((self.picked()[0], None));
    }

    fn delete_pages(&mut self) {
        self.commit();
        let picked = self.picked();
        let Some(d) = &self.doc else { return };
        if picked.len() >= d.pages.len() {
            self.say("A PDF needs at least one page.");
            return;
        }
        self.snap();
        let d = self.doc.as_mut().unwrap();
        let mut i = 0;
        d.pages.retain(|_| {
            i += 1;
            !picked.contains(&(i - 1))
        });
        let at = picked[0].min(d.pages.len() - 1);
        self.sel = BTreeSet::from([at]);
        self.anchor = at;
        self.obj = None;
        self.find.hits.clear();
        self.find.next_page = 0;
        let n = picked.len();
        self.say(format!("Deleted {n} page{}. Ctrl+Z brings {} back.", if n == 1 { "" } else { "s" }, if n == 1 { "it" } else { "them" }));
    }

    fn duplicate(&mut self) {
        self.commit();
        let picked = self.picked();
        self.snap();
        let ids: Vec<u64> = picked.iter().map(|_| self.id()).collect();
        let Some(d) = &mut self.doc else { return };
        let copies: Vec<PageState> =
            picked.iter().zip(ids).filter_map(|(i, uid)| d.pages.get(*i).cloned().map(|p| PageState { uid, ..p })).collect();
        let at = picked.last().unwrap() + 1;
        let n = copies.len();
        d.pages.splice(at..at, copies);
        self.sel = (at..at + n).collect();
    }

    fn insert_blank(&mut self) {
        self.commit();
        let at = self.picked().last().unwrap() + 1;
        let Some(d) = &self.doc else { return };
        let (w, h) = d.pages.get(at - 1).map_or((612.0, 792.0), |p| p.size());
        let src = match &self.blank {
            Some(s) if s.pages[0].crop[2] == w && s.pages[0].crop[3] == h => s.clone(),
            _ => Arc::new(Source::blank(w, h)),
        };
        self.blank = Some(src.clone());
        self.snap();
        let p = self.pages_of(&src);
        self.doc.as_mut().unwrap().pages.splice(at..at, p);
        self.sel = BTreeSet::from([at]);
        self.scroll_to = Some((at, None));
    }

    fn move_pages(&mut self, to: usize) {
        let picked = self.picked();
        let Some(d) = &self.doc else { return };
        let moved: Vec<PageState> = picked.iter().map(|i| d.pages[*i].clone()).collect();
        let at = to - picked.iter().filter(|i| **i < to).count();
        let same = picked.iter().enumerate().all(|(k, i)| *i == at + k);
        if same {
            return;
        }
        self.snap();
        let d = self.doc.as_mut().unwrap();
        let mut i = 0;
        d.pages.retain(|_| {
            i += 1;
            !picked.contains(&(i - 1))
        });
        let n = moved.len();
        d.pages.splice(at..at, moved);
        self.sel = (at..at + n).collect();
        self.anchor = at;
        self.scroll_to = Some((at, None));
    }

    fn place(&mut self, w: f32, h: f32) -> Option<(u64, [f32; 4])> {
        let p = self.doc.as_ref()?.pages.get(self.cur)?;
        let (pw, ph) = p.size();
        let k = (pw as f32 * 0.8 / w).min(ph as f32 * 0.8 / h).min(1.0);
        let (w, h) = (w * k, h * k);
        let x = (self.center[0] - w / 2.0).clamp(4.0, (pw as f32 - w - 4.0).max(4.0));
        let y = (self.center[1] - h / 2.0).clamp(4.0, (ph as f32 - h - 4.0).max(4.0));
        Some((p.uid, [x, y, x + w, y + h]))
    }

    fn place_image(&mut self) {
        self.commit();
        let Some(f) = rfd::FileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg"]).pick_file() else { return };
        self.image_from(&f);
    }

    fn image_from(&mut self, f: &Path) {
        match std::fs::read(f).map_err(|e| e.to_string()).and_then(load_picture) {
            Ok(p) => self.add_picture(p),
            Err(e) => self.dialog = Some(Dialog::Error(e)),
        }
    }

    fn add_picture(&mut self, p: Picture) {
        self.commit();
        let w = (p.w as f32 * 0.75).min(260.0);
        if let Some((uid, r)) = self.place(w, w * p.h as f32 / p.w as f32) {
            self.snap();
            let id = self.add_obj(uid, Kind::Image(Arc::new(p)), r, [0; 3], 0.0);
            self.obj = Some((uid, id));
            self.tool = Tool::Select;
        }
    }

    fn place_signature(&mut self) {
        let strokes = self.signature.clone();
        let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        for p in strokes.iter().flatten() {
            b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
        }
        let (w, h) = ((b[2] - b[0]).max(1.0), (b[3] - b[1]).max(1.0));
        let k = (170.0 / w).min(60.0 / h);
        if let Some((uid, r)) = self.place(w * k, h * k) {
            let k = (r[2] - r[0]) / w;
            let strokes = strokes
                .iter()
                .map(|s| s.iter().map(|p| [r[0] + (p[0] - b[0]) * k, r[1] + (p[1] - b[1]) * k]).collect())
                .collect();
            self.snap();
            let id = self.add_obj(uid, Kind::Ink { strokes, arrow: false }, r, self.color(Tool::Sign), 1.6);
            self.obj = Some((uid, id));
            self.tool = Tool::Select;
        }
    }

    fn mark(&self, t: Tool, at: [f32; 2]) -> (Kind, f32) {
        let s = self.mark;
        let p = |x: f32, y: f32| [at[0] + (x - 0.5) * s, at[1] + (y - 0.5) * s];
        let strokes = if t == Tool::Check {
            vec![vec![p(0.05, 0.55), p(0.36, 0.88), p(0.95, 0.12)]]
        } else {
            vec![vec![p(0.1, 0.1), p(0.9, 0.9)], vec![p(0.9, 0.1), p(0.1, 0.9)]]
        };
        (Kind::Ink { strokes, arrow: false }, (s * 0.13).max(0.8))
    }

    fn place_typed_signature(&mut self) {
        let (text, style, _) = self.signed.clone();
        let Some(p) = paint::signature(style, &text, self.color(Tool::Sign)) else { return };
        let k = (200.0 / p.w as f32).min(48.0 / p.h as f32);
        if let Some((uid, r)) = self.place(p.w as f32 * k, p.h as f32 * k) {
            self.snap();
            let id = self.add_obj(uid, Kind::Image(Arc::new(p)), r, [0; 3], 0.0);
            self.obj = Some((uid, id));
            self.tool = Tool::Select;
        }
    }

    fn pick_tool(&mut self, t: Tool) {
        self.commit();
        self.text_sel = None;
        match t {
            Tool::Image => return self.place_image(),
            Tool::Sign => {
                self.dialog = Some(Dialog::Sign { strokes: self.signature.clone(), drawing: false });
                return;
            }
            Tool::Select => {}
            _ => self.obj = None,
        }
        self.tool = t;
    }

    // ---- text positions -------------------------------------------------------------

    /// Nearest character to a point, and how far away its line is in PDF points.
    fn char_at(t: &PageText, u: (f64, f64)) -> Option<(usize, usize, f64)> {
        let mut best: Option<(usize, usize, f64)> = None;
        for (i, l) in t.lines.iter().enumerate() {
            let (x, y) = l.m.inv().at(u.0, u.1);
            let em = l.m.0[2].hypot(l.m.0[3]);
            let dy = (-0.22 - y).max(y - 0.86).max(0.0) * em;
            let dx = (-x).max(x - l.width).max(0.0) * em;
            let d = dy * 3.0 + dx;
            if best.is_none_or(|b| d < b.2) {
                let c = l.xs.iter().position(|c| (c.0 + c.1) as f64 / 2.0 > x).unwrap_or(l.xs.len());
                best = Some((i, c, d));
            }
        }
        best
    }

    /// Characters between two points: (line, from, to).
    fn span(t: &PageText, p: &PageState, a: [f32; 2], b: [f32; 2]) -> Vec<(usize, usize, usize)> {
        // Ctrl+A marks the whole page this way.
        if a[0] == f32::NEG_INFINITY {
            return t.lines.iter().enumerate().map(|(i, l)| (i, 0, l.xs.len())).collect();
        }
        let m = p.to_user();
        let f = |q: [f32; 2]| Self::char_at(t, m.at(q[0] as f64, q[1] as f64));
        let (Some(a), Some(b)) = (f(a), f(b)) else { return vec![] };
        let (a, b) = if (a.0, a.1) <= (b.0, b.1) { (a, b) } else { (b, a) };
        (a.0..=b.0)
            .map(|i| {
                let s = if i == a.0 { a.1 } else { 0 };
                let e = if i == b.0 { b.1 } else { t.lines[i].xs.len() };
                (i, s, e)
            })
            .filter(|s| s.2 > s.1)
            .collect()
    }

    fn copy_obj(&mut self) -> bool {
        let Some(o) = self.obj.and_then(|(u, i)| self.obj_mut(u, i).cloned()) else { return false };
        let text = match &o.kind {
            Kind::Text { text, .. } => text.clone(),
            _ => "[Copied object from PDF Editor]".into(),
        };
        self.ctx.copy_text(text.clone());
        self.clip = Some((o, text));
        self.pastes = 0.0;
        true
    }

    fn paste_text(&mut self, text: String) {
        let page = |a: &App| a.doc.as_ref().and_then(|d| d.pages.get(a.cur)).map(|p| (p.uid, p.size(), p.total_rot()));
        let Some((uid, (pw, ph), rot)) = page(self) else { return };
        self.tool = Tool::Select;
        self.text_sel = None;
        if let Some((mut o, t)) = self.clip.clone()
            && t == text.replace("\r\n", "\n")
        {
            let (w, h) = (o.rect[2] - o.rect[0], o.rect[3] - o.rect[1]);
            // A little further along each time, so copies don't hide each other.
            self.pastes += 1.0;
            let d = 12.0 * self.pastes;
            let x = (o.rect[0] + d).clamp(0.0, (pw as f32 - w).max(0.0));
            let y = (o.rect[1] + d).clamp(0.0, (ph as f32 - h).max(0.0));
            o.translate(x - o.rect[0], y - o.rect[1]);
            o.rot = rot;
            o.id = self.id();
            self.snap();
            self.obj = Some((uid, o.id));
            if let Some(p) = self.page_mut(uid) {
                p.objs.push(o);
            }
            return;
        }
        let text = text.trim_end().replace('\t', "    ");
        if text.is_empty() {
            return;
        }
        // Added text doesn't wrap by itself, so break long lines to fit the page.
        let max = pw * 0.8 / self.size as f64;
        let mut lines: Vec<String> = Vec::new();
        for para in text.chars().take(20_000).collect::<String>().split('\n') {
            let mut l = String::new();
            for word in para.split(' ') {
                if !l.is_empty() && self.font.width(&encodable(&format!("{l} {word}"))) > max {
                    lines.push(std::mem::take(&mut l));
                } else if !l.is_empty() {
                    l.push(' ');
                }
                l.push_str(word);
            }
            lines.push(l);
        }
        let text = lines.join("\n");
        let w = lines.iter().map(|l| self.font.width(&encodable(l))).fold(0.0, f64::max) as f32 * self.size;
        let h = lines.len() as f32 * self.size * LINE_HEIGHT as f32;
        let x = (self.center[0] - w / 2.0).max(8.0);
        let y = (self.center[1] - h / 2.0).max(8.0);
        self.snap();
        let kind = Kind::Text { text, size: self.size, font: self.font };
        let id = self.add_obj(uid, kind, [x, y, x, y], self.color(Tool::Text), 0.0);
        self.obj = Some((uid, id));
    }

    fn paste_picture(&mut self, im: &egui::ColorImage) {
        let [w, h] = im.resolution();
        if w * h == 0 || w * h > 100_000_000 {
            return self.say("That picture is too large to paste.");
        }
        let rgba = im.pixels().iter().flat_map(|c| c.to_srgba_unmultiplied()).collect();
        self.add_picture(Picture { w: w as u32, h: h as u32, rgba, jpeg: None });
    }

    fn copy(&mut self) {
        let Some((uid, a, b)) = self.text_sel else { return };
        let Some(p) = self.page(uid).cloned() else { return };
        let t = self.page_text(&p);
        let s: Vec<String> = Self::span(&t, &p, a, b)
            .into_iter()
            .map(|(l, a, b)| match p.edits.get(&l) {
                Some(e) => e.text.clone(),
                None => t.lines[l].text.chars().skip(a).take(b - a).collect(),
            })
            .collect();
        if !s.is_empty() {
            self.ctx.copy_text(s.join("\n"));
            self.say("Copied");
        }
    }

    // ---- search ---------------------------------------------------------------------

    fn search(&mut self) {
        if !self.find.open || self.find.query.trim().is_empty() {
            return;
        }
        let t0 = std::time::Instant::now();
        let q: Vec<char> = self.find.query.to_lowercase().chars().collect();
        while t0.elapsed().as_millis() < 10 {
            let Some(p) = self.doc.as_ref().and_then(|d| d.pages.get(self.find.next_page)).cloned() else { return };
            self.find.next_page += 1;
            let t = self.page_text(&p);
            for (i, l) in t.lines.iter().enumerate() {
                let edited = p.edits.get(&i);
                let s: Vec<char> = edited
                    .map_or(&l.text, |e| &e.text)
                    .chars()
                    .map(|c| c.to_lowercase().next().unwrap_or(c))
                    .collect();
                for a in 0..(s.len() + 1).saturating_sub(q.len()) {
                    if s[a..a + q.len()] == q[..] {
                        let end = if edited.is_some() { l.xs.len() } else { a + q.len() };
                        self.find.hits.push((p.uid, i, if edited.is_some() { 0 } else { a }, end));
                    }
                }
            }
        }
        self.ctx.request_repaint();
    }

    fn jump(&mut self) {
        let Some(&(uid, l, a, b)) = self.find.hits.get(self.find.cur) else { return };
        let Some(i) = self.doc.as_ref().and_then(|d| d.pages.iter().position(|p| p.uid == uid)) else { return };
        let p = self.doc.as_ref().unwrap().pages[i].clone();
        let t = self.page_text(&p);
        let l = &t.lines[l];
        let r = l.m.then(p.to_user().inv()).bbox(l.em_rect(a, b));
        self.scroll_to = Some((i, Some(r.map(|v| v as f32))));
    }

    // ---- interface ------------------------------------------------------------------

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() || self.preview.is_some() {
            return;
        }
        let cmd = Modifiers::COMMAND;
        let shift = Modifiers::COMMAND | Modifiers::SHIFT;
        let hit = |m, k| ctx.input_mut(|i| i.consume_key(m, k));
        if hit(Modifiers::NONE, K::F1) {
            self.dialog = Some(Dialog::Keys);
        }
        if hit(cmd, K::O) {
            self.guard(After::OpenDialog);
        }
        if self.doc.is_none() {
            return;
        }
        if hit(shift, K::S) {
            self.save(true);
        }
        if hit(cmd, K::S) {
            self.save(false);
        }
        if hit(cmd, K::P) {
            self.print();
        }
        if hit(cmd, K::F) {
            self.find.open = true;
            self.find.focus = true;
        }
        if hit(cmd, K::G) {
            self.goto_focus = true;
        }
        if hit(cmd, K::Num0) {
            self.fit = Fit::Width;
        }
        if hit(cmd, K::Num1) {
            self.set_zoom(1.0, None);
        }
        if hit(cmd, K::Plus) || hit(cmd, K::Equals) {
            self.set_zoom(self.zoom * 1.25, None);
        }
        if hit(cmd, K::Minus) {
            self.set_zoom(self.zoom / 1.25, None);
        }
        // Esc takes the keyboard away from a text box before we get here, so also check whether
        // one is open: these keys belong to it.
        if ctx.egui_wants_keyboard_input() || self.editing.is_some() {
            return;
        }
        if hit(shift, K::Z) || hit(cmd, K::Y) {
            self.undo(true);
        }
        if hit(cmd, K::Z) {
            self.undo(false);
        }
        for e in ctx.input(|i| i.events.clone()) {
            match e {
                egui::Event::Copy => {
                    if self.copy_obj() {
                        self.say("Copied");
                    } else {
                        self.copy();
                    }
                }
                egui::Event::Cut => {
                    if self.copy_obj() {
                        self.delete_obj();
                    }
                }
                egui::Event::Paste(t) => self.paste_text(t),
                egui::Event::PasteImage(im) => self.paste_picture(&im),
                _ => {}
            }
        }
        if self.pages_focused && hit(cmd, K::A) {
            self.sel = (0..self.doc.as_ref().unwrap().pages.len()).collect();
        } else if hit(cmd, K::A) && let Some(uid) = self.doc.as_ref().and_then(|d| d.pages.get(self.cur)).map(|p| p.uid) {
            self.obj = None;
            self.text_sel = Some((uid, [f32::NEG_INFINITY; 2], [f32::INFINITY; 2]));
        }
        if hit(Modifiers::NONE, K::Delete) || hit(Modifiers::NONE, K::Backspace) {
            if self.obj.is_some() {
                self.delete_obj();
            } else if self.pages_focused {
                self.delete_pages();
            }
        }
        // With a menu open, Esc only closes that.
        if !egui::Popup::is_any_open(ctx) && hit(Modifiers::NONE, K::Escape) {
            if self.obj.is_some() || self.text_sel.is_some() {
                self.obj = None;
                self.text_sel = None;
            } else if self.find.open {
                self.find.open = false;
            } else {
                self.tool = Tool::Select;
            }
        }
        if let Some((uid, id)) = self.obj {
            for (k, d) in [(K::ArrowLeft, (-1., 0.)), (K::ArrowRight, (1., 0.)), (K::ArrowUp, (0., -1.)), (K::ArrowDown, (0., 1.))] {
                if hit(Modifiers::NONE, k) {
                    self.snap();
                    if let Some(o) = self.obj_mut(uid, id) {
                        o.translate(d.0, d.1);
                    }
                }
            }
        } else {
            let h = ctx.content_rect().height() * 0.8;
            for (k, d) in [(K::ArrowUp, -60.0), (K::ArrowDown, 60.0), (K::PageUp, -h), (K::PageDown, h), (K::Home, -1e9), (K::End, 1e9)] {
                if hit(Modifiers::NONE, k) {
                    self.slide(d, 0.2);
                }
            }
        }
        for (t, ..) in Tool::ALL {
            if hit(Modifiers::NONE, t.key()) {
                self.pick_tool(t);
            }
        }
    }

    fn slide(&mut self, by: f32, time: f32) {
        let y = self.offset.y;
        let g = self.glide.get_or_insert(Glide { pos: y, to: y, vel: 0.0, time });
        // Further clicks add to the distance and keep the speed already built up.
        g.to = (g.to + by).clamp(0.0, self.max_y);
        g.time = time;
        self.ctx.request_repaint();
    }

    fn set_zoom(&mut self, z: f32, about: Option<egui::Vec2>) {
        let z = z.clamp(0.1, 8.0);
        let k = z / self.zoom;
        let a = about.unwrap_or(vec2(0.0, 0.0));
        // Keep the content under the pointer where it is.
        self.set_offset = Some((self.offset + a) * k - a);
        self.zoom = z;
        self.fit = Fit::Free;
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let has = self.doc.is_some();
        ui.horizontal(|ui| {
            ui.menu_button("File", |ui| {
                ui.set_min_width(190.0);
                if ui.add(egui::Button::new("Open…").shortcut_text("Ctrl+O")).clicked() {
                    self.guard(After::OpenDialog);
                }
                ui.add_enabled_ui(!self.recent.is_empty(), |ui| {
                    ui.menu_button("Open recent", |ui| self.recent_menu(ui));
                });
                ui.separator();
                if ui.add_enabled(has, egui::Button::new("Save").shortcut_text("Ctrl+S")).clicked() {
                    self.save(false);
                }
                if ui.add_enabled(has, egui::Button::new("Save as…").shortcut_text("Ctrl+Shift+S")).clicked() {
                    self.save(true);
                }
                if ui.add_enabled(has, egui::Button::new("Print…").shortcut_text("Ctrl+P")).clicked() {
                    self.print();
                }
                ui.add_enabled_ui(has, |ui| ui.menu_button("Export to", |ui| self.export_menu(ui, None)));
                if ui.add_enabled(has, egui::Button::new("Password…")).clicked() {
                    self.commit();
                    self.dialog = Some(Dialog::Lock { a: String::new(), b: String::new() });
                }
                ui.separator();
                if ui.add(egui::Button::new("Keyboard shortcuts").shortcut_text("F1")).clicked() {
                    self.dialog = Some(Dialog::Keys);
                }
                if ui.button("About PDF Editor").clicked() {
                    self.dialog = Some(Dialog::About);
                }
                if ui.button("Exit").clicked() {
                    self.guard(After::Quit);
                }
            });
            ui.add_enabled_ui(has, |ui| {
                ui.menu_button("Pages", |ui| self.page_menu(ui));
                ui.separator();
                let d = self.doc.as_ref();
                let (u, r) = d.map_or((false, false), |d| (!d.undo.is_empty(), !d.redo.is_empty()));
                if ui.add_enabled(u, egui::Button::new("Undo")).on_hover_text("Ctrl+Z").clicked() {
                    self.undo(false);
                }
                if ui.add_enabled(r, egui::Button::new("Redo")).on_hover_text("Ctrl+Y").clicked() {
                    self.undo(true);
                }
                ui.separator();
                if ui.button("−").on_hover_text("Zoom out (Ctrl+−)").clicked() {
                    self.set_zoom(self.zoom / 1.25, None);
                }
                ui.menu_button(format!("{:.0}%", self.zoom * 100.0), |ui| {
                    if ui.button("Fit width").clicked() {
                        self.fit = Fit::Width;
                    }
                    if ui.button("Fit page").clicked() {
                        self.fit = Fit::Page;
                    }
                    for z in [0.5, 0.75, 1.0, 1.5, 2.0, 4.0] {
                        if ui.button(format!("{:.0}%", z * 100.0)).clicked() {
                            self.set_zoom(z, None);
                        }
                    }
                });
                if ui.button("+").on_hover_text("Zoom in (Ctrl++)").clicked() {
                    self.set_zoom(self.zoom * 1.25, None);
                }
                if let Some(d) = &self.doc {
                    ui.separator();
                    let n = d.pages.len();
                    ui.label("Page");
                    let id = egui::Id::unique("goto");
                    if !ui.memory(|m| m.has_focus(id)) {
                        self.goto = (self.cur + 1).min(n).to_string();
                    }
                    let r = ui.add(egui::TextEdit::singleline(&mut self.goto).id(id).desired_width(30.0).align(Align2::CENTER_CENTER)).on_hover_text("Type a page number (Ctrl+G)");
                    if std::mem::take(&mut self.goto_focus) {
                        r.request_focus();
                    }
                    if r.gained_focus() {
                        let mut st = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                        let all = egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(self.goto.chars().count()));
                        st.cursor.set_char_range(Some(all));
                        egui::TextEdit::store_state(ui.ctx(), id, st);
                    }
                    if r.lost_focus() && ui.input(|i| i.key_pressed(K::Enter)) && let Ok(k) = self.goto.trim().parse::<usize>() {
                        self.scroll_to = Some((k.clamp(1, n) - 1, None));
                    }
                    ui.label(format!("of {n}"));
                }
            });
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let dirty = self.doc.as_ref().is_some_and(|d| d.dirty);
                let b = egui::Button::new(RichText::new("Save").color(if dirty { Color32::WHITE } else { ui.visuals().weak_text_color() }));
                let b = if dirty { b.fill(ACCENT) } else { b };
                if ui.add_enabled(dirty && self.working.is_none(), b).on_hover_text("Ctrl+S").clicked() {
                    self.save(false);
                }
                if ui.add_enabled(has && self.working.is_none(), egui::Button::new("Print")).on_hover_text("Ctrl+P").clicked() {
                    self.print();
                }
                if ui.add_enabled(has, egui::Button::new("Find")).on_hover_text("Ctrl+F").clicked() {
                    self.find.open = !self.find.open;
                    self.find.focus = true;
                }
                if let Some(w) = self.working {
                    ui.label(w);
                    ui.spinner();
                }
            });
        });
    }

    fn page_menu(&mut self, ui: &mut egui::Ui) {
        ui.set_min_width(190.0);
        let n = self.picked().len();
        let s = if n == 1 { "page".to_string() } else { format!("{n} pages") };
        if ui.button("Rotate right").clicked() {
            self.rotate(90);
        }
        if ui.button("Rotate left").clicked() {
            self.rotate(-90);
        }
        if ui.button(format!("Duplicate {s}")).clicked() {
            self.duplicate();
        }
        if ui.button(format!("Delete {s}")).clicked() {
            self.delete_pages();
        }
        ui.separator();
        if ui.button("Insert blank page").clicked() {
            self.insert_blank();
        }
        if ui.button("Insert another PDF…").clicked() {
            self.insert_pdf();
        }
        if ui.button("Add page numbers…").clicked() {
            self.commit();
            self.dialog = Some(Dialog::Numbers { style: 0, place: 1, first: 1 });
        }
        if ui.button(format!("Save {s} as new PDF…")).clicked() {
            self.extract();
        }
        let picked = self.picked();
        ui.menu_button(format!("Export {s} to"), |ui| self.export_menu(ui, Some(picked)));
    }

    fn tool_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (t, name, tip) in Tool::ALL {
                let on = self.tool == t;
                let (r, resp) = ui.allocate_exact_size(vec2(58.0, 46.0), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, name));
                let v = ui.visuals();
                let fill = if on {
                    v.selection.bg_fill
                } else if resp.hovered() {
                    v.widgets.hovered.bg_fill
                } else {
                    Color32::TRANSPARENT
                };
                let c = if on { v.selection.stroke.color } else { v.text_color() };
                ui.painter().rect_filled(r, 5.0, fill);
                crate::icons::tool(ui.painter(), Rect::from_center_size(r.center_top() + vec2(0.0, 16.0), vec2(20.0, 20.0)), t, c);
                ui.painter().text(r.center_bottom() - vec2(0.0, 9.5), Align2::CENTER_CENTER, name, FontId::proportional(11.0), c);
                if resp.on_hover_text(tip).clicked() {
                    self.pick_tool(t);
                }
                if matches!(t, Tool::EditText | Tool::Box | Tool::Cross) {
                    ui.separator();
                }
            }
        });
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            self.options(ui);
        });
    }

    /// Color, size and so on for the selected object, or for what the tool will add next.
    fn options(&mut self, ui: &mut egui::Ui) {
        if let Some(e) = self.editing.as_ref().filter(|e| matches!(e.target, Target::Line(_))) {
            let (uid, scale, color) = (e.uid, e.scale, e.color);
            let Target::Line(i) = e.target else { return };
            let Some(p) = self.page(uid).cloned() else { return };
            let t = self.page_text(&p);
            let Some(l) = t.lines.get(i) else { return };
            let em = l.m.0[2].hypot(l.m.0[3]);
            let mut size = (em * scale * 10.0).round() / 10.0;
            let was = size;
            let mut c = color.unwrap_or(l.color());
            ui.label("Size");
            ui.add(egui::DragValue::new(&mut size).range(2.0..=300.0).speed(0.2).max_decimals(1));
            swatches(ui, &mut c, false);
            ui.weak("Enter to apply, Esc to cancel. Drag the tab or border to move it.");
            if let Some(e) = &mut self.editing {
                if size != was {
                    e.scale = size / em;
                }
                if c != color.unwrap_or(l.color()) {
                    e.color = Some(c);
                }
            }
            return;
        }
        if self.obj.is_none() && self.tool == Tool::Highlight {
            ui.selectable_value(&mut self.ink, 0, "Highlight");
            ui.selectable_value(&mut self.ink, 1, "Underline");
            ui.selectable_value(&mut self.ink, 2, "Strike out");
            ui.separator();
            let key = if self.ink == 0 { Tool::Highlight } else { Tool::Line };
            let mut c = self.color(key);
            if swatches(ui, &mut c, self.ink == 0) {
                self.colors.insert(key, c);
            }
            ui.weak(if self.ink == 0 { "Drag across text, or draw a box anywhere." } else { "Drag across text." });
            return;
        }
        let sel = self.obj.and_then(|(u, i)| self.obj_mut(u, i).cloned());
        let (kind, tool) = match &sel {
            Some(o) => match &o.kind {
                Kind::Text { .. } => (Tool::Text, false),
                Kind::Ink { .. } => (Tool::Pen, false),
                Kind::Highlight => (Tool::Highlight, false),
                Kind::Box { .. } => (Tool::Box, false),
                Kind::Cover => (Tool::Cover, false),
                Kind::Redact => (Tool::Redact, false),
                Kind::Image(_) => (Tool::Image, false),
            },
            None => (self.tool, true),
        };
        let mut o = sel.clone().unwrap_or(Obj {
            id: 0,
            rot: 0,
            rect: [0.0; 4],
            kind: Kind::Text { text: String::new(), size: self.size, font: self.font },
            color: self.color(kind),
            width: self.width,
        });
        let mut changed = false;
        if !matches!(kind, Tool::Select | Tool::EditText | Tool::Redact | Tool::Image) {
            changed |= swatches(ui, &mut o.color, kind == Tool::Highlight);
        }
        if kind == Tool::Text
            && let Kind::Text { size, font, .. } = &mut o.kind
        {
            ui.separator();
            egui::ComboBox::from_id_salt("font")
                .width(110.0)
                .selected_text(match font.family {
                    Family::Sans => "Helvetica",
                    Family::Serif => "Times",
                    Family::Mono => "Courier",
                })
                .show_ui(ui, |ui| {
                    for (f, n) in [(Family::Sans, "Helvetica"), (Family::Serif, "Times"), (Family::Mono, "Courier")] {
                        changed |= ui.selectable_value(&mut font.family, f, n).changed();
                    }
                });
            changed |= ui.toggle_value(&mut font.bold, RichText::new("Bold").strong()).changed();
            changed |= ui.add(egui::DragValue::new(size).range(4.0..=300.0).speed(0.25).max_decimals(1).suffix(" pt")).changed();
        }
        if matches!(kind, Tool::Check | Tool::Cross) {
            ui.separator();
            ui.label("Size");
            ui.add(egui::Slider::new(&mut self.mark, 5.0..=80.0).logarithmic(true).max_decimals(0));
        }
        if matches!(kind, Tool::Pen | Tool::Line | Tool::Arrow | Tool::Box) {
            ui.separator();
            ui.label("Thickness");
            changed |= ui.add(egui::Slider::new(&mut o.width, 0.5..=20.0).logarithmic(true).max_decimals(1)).changed();
        }
        if let Kind::Box { filled } = &mut o.kind {
            changed |= ui.checkbox(filled, "Filled").changed();
        }
        if changed {
            if tool {
                self.colors.insert(kind, o.color);
                self.width = o.width;
                if let Kind::Text { size, font, .. } = o.kind {
                    self.size = size;
                    self.font = font;
                }
            } else if let Some((u, i)) = self.obj {
                // One undo step per drag of a slider, not one per frame.
                let held = ui.input(|i| i.pointer.any_down() && !i.pointer.any_pressed());
                if !(held && self.doc.as_ref().is_some_and(|d| d.edits == ui.data(|x| x.get_temp(egui::Id::unique("optedit")).unwrap_or(0)))) {
                    self.snap();
                    let e = self.doc.as_ref().map_or(0, |d| d.edits);
                    ui.data_mut(|x| x.insert_temp(egui::Id::unique("optedit"), e));
                }
                if let Some(dst) = self.obj_mut(u, i) {
                    *dst = o.clone();
                    dst.refit();
                }
            }
        }
        if let Some(o) = &sel {
            ui.separator();
            if ui.button("Delete").clicked() {
                self.delete_obj();
                return;
            }
            if let Kind::Text { text, .. } = &o.kind {
                let bad = self.editing.as_ref().map_or(text, |e| &e.buf).chars().any(|c| c != '\n' && winansi(c).is_none());
                if bad {
                    ui.colored_label(ui.visuals().error_fg_color, "Characters outside Western European alphabets are saved as ?");
                }
            }
        }
        let hint = match kind {
            _ if sel.is_some() => "",
            Tool::Select => "Click something you added to move it. Drag across text to copy it. Click form fields to fill them in.",
            Tool::EditText => "Click a line of text to change it, or drag it to move it.",
            Tool::Text => "Click where the text should go. Drag text you added to move it.",
            Tool::Check | Tool::Cross => "Click where the mark should go.",
            Tool::Cover => "Covers visually only. Use Redact for anything private.",
            Tool::Redact => "Drag over what must go. On saving, the whole page becomes an image so nothing underneath survives.",
            _ => "",
        };
        ui.weak(hint);
    }

    fn sidebar(&mut self, ui: &mut egui::Ui, jobs: &mut Vec<Job>) {
        if self.doc.as_ref().is_some_and(|d| !d.base.outline.is_empty()) {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.show_marks, false, "Pages");
                ui.selectable_value(&mut self.show_marks, true, "Bookmarks");
            });
            ui.add_space(2.0);
            if self.show_marks {
                return self.bookmarks(ui);
            }
        }
        let Some(d) = &self.doc else { return };
        let n = d.pages.len();
        let w = (ui.available_width() - 34.0).clamp(60.0, 240.0);
        let heights: Vec<f32> = d.pages.iter().map(|p| p.size()).map(|(pw, ph)| (w * (ph / pw) as f32).min(w * 1.8) + 26.0).collect();
        let mut tops = vec![0.0f32];
        for h in &heights {
            tops.push(tops.last().unwrap() + h);
        }
        let pages = d.pages.clone();
        let cur = self.cur;
        let follow = ui.data(|x| x.get_temp::<usize>(egui::Id::unique("followed"))) != Some(cur);
        egui::ScrollArea::vertical().auto_shrink(false).show_viewport(ui, |ui, view| {
            ui.set_height(*tops.last().unwrap());
            let o = ui.min_rect().min;
            let mut drop_at = None;
            for (i, p) in pages.iter().enumerate() {
                let r = Rect::from_min_size(o + vec2(0.0, tops[i]), vec2(ui.available_width(), heights[i]));
                if i == cur && follow {
                    ui.data_mut(|x| x.insert_temp(egui::Id::unique("followed"), cur));
                    if tops[i] < view.min.y || tops[i + 1] > view.max.y {
                        ui.scroll_to_rect(r, None);
                    }
                }
                if tops[i + 1] < view.min.y - 200.0 || tops[i] > view.max.y + 200.0 {
                    continue;
                }
                let resp = ui.interact(r, egui::Id::unique(("thumb", p.uid)), Sense::click_and_drag());
                let (pw, ph) = p.size();
                let z = (w / pw as f32).min(w * 1.8 / ph as f32);
                let pr = Rect::from_center_size(r.center() - vec2(0.0, 8.0), vec2(pw as f32 * z, ph as f32 * z));
                let on = self.sel.contains(&i);
                if on {
                    ui.painter().rect_filled(r.shrink2(vec2(4.0, 1.0)), 5.0, ui.visuals().selection.bg_fill);
                } else if resp.hovered() {
                    ui.painter().rect_filled(r.shrink2(vec2(4.0, 1.0)), 5.0, ui.visuals().widgets.hovered.weak_bg_fill);
                }
                self.draw_page(ui, p, pr, z, true, jobs);
                let edge = if i == cur { Stroke::new(2.0, ACCENT) } else { Stroke::new(1.0, Color32::from_gray(150)) };
                ui.painter().rect_stroke(pr, 0.0, edge, StrokeKind::Outside);
                let c = if on { ui.visuals().selection.stroke.color } else { ui.visuals().text_color() };
                ui.painter().text(pos2(r.center().x, r.max.y - 11.0), Align2::CENTER_CENTER, format!("{}", i + 1), FontId::proportional(11.5), c);

                if resp.clicked() || resp.secondary_clicked() || resp.drag_started() {
                    self.commit();
                    self.obj = None;
                    self.pages_focused = true;
                    let m = ui.input(|i| i.modifiers);
                    if resp.clicked() && m.command {
                        if !self.sel.remove(&i) {
                            self.sel.insert(i);
                        }
                        self.anchor = i;
                    } else if resp.clicked() && m.shift {
                        self.sel = (self.anchor.min(i)..=self.anchor.max(i)).collect();
                    } else {
                        if resp.clicked() || !on {
                            self.sel = BTreeSet::from([i]);
                        }
                        self.anchor = i;
                    }
                    if resp.clicked() {
                        self.scroll_to = Some((i, None));
                    }
                    self.page_drag = resp.drag_started();
                }
                resp.context_menu(|ui| self.page_menu(ui));
            }
            if self.page_drag {
                if let Some(q) = ui.input(|i| i.pointer.interact_pos()) {
                    let y = q.y - o.y;
                    let at = (0..n).find(|i| y < tops[*i] + heights[*i] / 2.0).unwrap_or(n);
                    drop_at = Some(at);
                    let ly = o.y + tops[at];
                    ui.painter().hline(r_x(ui), ly, Stroke::new(3.0, ACCENT));
                    let clip = ui.clip_rect();
                    if q.y > clip.max.y - 30.0 {
                        ui.scroll_with_delta(vec2(0.0, -12.0));
                        ui.ctx().request_repaint();
                    } else if q.y < clip.min.y + 30.0 {
                        ui.scroll_with_delta(vec2(0.0, 12.0));
                        ui.ctx().request_repaint();
                    }
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                }
                if ui.input(|i| i.pointer.any_released()) {
                    self.page_drag = false;
                    if let Some(at) = drop_at {
                        self.move_pages(at);
                    }
                }
            }
        });
    }

    /// The page's picture plus the objects added to it.
    fn draw_page(&mut self, ui: &egui::Ui, p: &PageState, r: Rect, zoom: f32, thumb: bool, jobs: &mut Vec<Job>) {
        let painter = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
        painter.rect_filled(r, 0.0, Color32::WHITE);
        let ppp = ui.ctx().pixels_per_point();
        let (pw, ph) = p.size();
        let max = ui.input(|i| i.max_texture_side) as f64;
        let mut s = (zoom * ppp) as f64;
        // Keep very deep zoom from using gigabytes of memory.
        s = s.min((20e6 / (pw * ph)).sqrt()).min(max / pw.max(ph));
        let key = Key { uid: p.uid, rev: p.rev, thumb, scale: ((s * 100.0).round() as u32).max(2) };
        // Until the sharp picture is ready, a blurry thumbnail beats an empty page.
        let which = thumb || !self.tex.contains_key(&(p.uid, thumb));
        let have = self.tex.get_mut(&(p.uid, which));
        let ok = have.as_ref().is_some_and(|t| t.key == key);
        if let Some(t) = have {
            t.seen = self.frame;
            let turns = (p.rot.rem_euclid(360) / 90) as usize;
            let uv = [pos2(0., 0.), pos2(1., 0.), pos2(1., 1.), pos2(0., 1.)];
            let mut m = egui::Mesh::with_texture(t.tex.id());
            for (i, c) in [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()].into_iter().enumerate() {
                m.vertices.push(egui::epaint::Vertex { pos: c, uv: uv[(i + 4 - turns) % 4], color: Color32::WHITE });
            }
            m.indices = vec![0, 1, 2, 0, 2, 3];
            painter.add(Shape::mesh(m));
        } else if self.failed.contains(&key) {
            painter.text(r.center(), Align2::CENTER_CENTER, "This page can't be shown", FontId::proportional(13.0), Color32::GRAY);
        }
        if !ok && !self.failed.contains(&key) {
            let mut page = p.clone();
            page.objs = vec![];
            jobs.push(Job { key, page });
        }
        let editing = self.editing.as_ref().and_then(|e| match e.target {
            Target::Obj(id) if !thumb => Some(id),
            _ => None,
        });
        for o in &p.objs {
            if Some(o.id) != editing {
                paint::obj(&painter, &mut self.pics, o, paint::screen_map(p, o.rot, r, zoom));
            }
        }
    }

    fn canvas(&mut self, ui: &mut egui::Ui, jobs: &mut Vec<Job>) {
        let area = ui.available_rect_before_wrap();
        let Some(d) = &self.doc else { return };
        let pages = d.pages.clone();
        let widest = pages.iter().map(|p| p.size().0).fold(1.0, f64::max) as f32;
        let before = self.zoom;
        match self.fit {
            Fit::Width => self.zoom = ((area.width() - 2.0 * GAP - 14.0) / (widest * BASE)).clamp(0.1, 2.0),
            Fit::Page => {
                let (w, h) = pages.get(self.cur).map_or((612.0, 792.0), |p| p.size());
                self.zoom = ((area.width() - 2.0 * GAP - 14.0) / (w as f32 * BASE)).min((area.height() - 2.0 * GAP) / (h as f32 * BASE)).clamp(0.1, 4.0);
            }
            Fit::Free => {}
        }
        if self.zoom != before && self.set_offset.is_none() {
            self.set_offset = Some(self.offset * (self.zoom / before));
        }
        if let Some(q) = ui.input(|i| i.pointer.hover_pos()).filter(|q| area.contains(*q) && self.dialog.is_none() && self.preview.is_none()) {
            let z = ui.input(|i| i.zoom_delta());
            if z != 1.0 {
                self.set_zoom(self.zoom * z, Some(q - area.min));
            }
        }
        let z = self.zoom * BASE;
        let mut tops = vec![GAP];
        for p in &pages {
            tops.push(tops.last().unwrap() + p.size().1 as f32 * z + GAP);
        }
        let full = vec2((widest * z + 2.0 * GAP).max(area.width() - 14.0), *tops.last().unwrap());

        if let Some((i, r)) = self.scroll_to.take()
            && let Some(p) = pages.get(i)
        {
            let y = tops[i];
            let left = (full.x - p.size().0 as f32 * z) / 2.0;
            self.set_offset = Some(match r {
                Some(r) => {
                    let x = left + r[0] * z;
                    let x = if x > self.offset.x && left + r[2] * z < self.offset.x + area.width() { self.offset.x } else { x - 80.0 };
                    vec2(x, y + r[1] * z - area.height() * 0.35)
                }
                None => vec2(self.offset.x, y - GAP / 2.0),
            });
        }
        // Jumps, zooming and grabbing the scroll bar all take over from a slide.
        if self.set_offset.is_some() || ui.input(|i| i.pointer.primary_pressed()) {
            self.glide = None;
        }
        self.max_y = (full.y - area.height()).max(0.0);
        if let Some(g) = &mut self.glide {
            g.to = g.to.min(self.max_y);
            let more = g.step(ui.input(|i| i.stable_dt).min(0.05));
            self.set_offset = Some(vec2(self.offset.x, g.pos));
            if more {
                ui.ctx().request_repaint();
            } else {
                self.glide = None;
            }
        }
        // Middle button, or Space with the left one, drags the page around.
        let typing = ui.ctx().egui_wants_keyboard_input() || self.dialog.is_some() || self.preview.is_some();
        let (grab, delta, end) = ui.input(|i| {
            let p = &i.pointer;
            let over = p.press_origin().is_some_and(|q| area.contains(q));
            ((p.middle_down() || (i.key_down(K::Space) && p.primary_down())) && over, p.delta(), p.any_released())
        });
        self.panning = (grab && !typing) || (self.panning && end);
        if self.panning {
            self.glide = None;
            self.set_offset = Some((self.offset - delta).max(vec2(0.0, 0.0)));
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        let mut sa = egui::ScrollArea::both()
            .auto_shrink(false)
            // Dragging belongs to the tools.
            .scroll_source(egui::scroll_area::ScrollSource { drag: egui::scroll_area::DragScroll::Never, ..Default::default() });
        if let Some(o) = self.set_offset.take() {
            let max = (full - area.size() + vec2(14.0, 14.0)).max(vec2(0.0, 0.0));
            sa = sa.scroll_offset(o.clamp(vec2(0.0, 0.0), max));
        }
        let out = sa.show_viewport(ui, |ui, view| {
            ui.set_min_size(full);
            let o = ui.min_rect().min;
            let mid = view.center().y;
            let cur = (0..pages.len()).find(|i| tops[i + 1] > mid).unwrap_or(pages.len() - 1);
            self.cur = cur;
            let first = (0..pages.len()).find(|i| tops[i + 1] > view.min.y).unwrap_or(0);
            let mut near = Vec::new();
            for i in first..pages.len() {
                if tops[i] > view.max.y {
                    // Get the pages around the view ready before they scroll into it.
                    near.extend(i..(i + 2).min(pages.len()));
                    break;
                }
                let p = &pages[i];
                let (w, h) = p.size();
                let min = o + vec2((full.x - w as f32 * z) / 2.0, tops[i]);
                // Whole pixels, or the page picture would look soft.
                let min = pos2(ui.painter().round_to_pixel_center(min.x), ui.painter().round_to_pixel_center(min.y)) - egui::Vec2::splat(0.5 / ui.pixels_per_point());
                let r = Rect::from_min_size(min, vec2(w as f32 * z, h as f32 * z));
                if i == cur {
                    let c = ui.clip_rect().intersect(r).center() - r.min;
                    self.center = [c.x / z, c.y / z];
                }
                ui.painter().rect_filled(r.translate(vec2(0.0, 2.0)).expand(1.5), 1.0, Color32::from_black_alpha(45));
                self.draw_page(ui, p, r, z, false, jobs);
                self.page_input(ui, p, r, z);
            }
            near.extend(first.checked_sub(1));
            for i in near {
                let r = Rect::from_min_size(pos2(-9e4, 0.0), vec2(1.0, 1.0));
                self.draw_page(ui, &pages[i], r, z, false, jobs);
            }
        });
        self.offset = out.state.clamped_offset();
    }

    fn page_input(&mut self, ui: &mut egui::Ui, p: &PageState, r: Rect, z: f32) {
        let resp = ui.interact(r, egui::Id::unique(("page", p.uid)), Sense::click_and_drag());
        let painter = ui.painter().with_clip_rect(ui.clip_rect());
        let view = |q: Pos2| [(q.x - r.min.x) / z, (q.y - r.min.y) / z];
        let to_screen = p.to_user().inv().then(M([z as f64, 0.0, 0.0, z as f64, r.min.x as f64, r.min.y as f64]));
        let hover = resp.hover_pos();
        let origin = ui.input(|i| i.pointer.press_origin());
        let now = resp.interact_pointer_pos();
        let uid = p.uid;

        // Search results and selected text.
        if self.find.open && !self.find.hits.is_empty() {
            let t = self.page_text(&p);
            for (k, h) in self.find.hits.iter().enumerate().filter(|(_, h)| h.0 == uid) {
                if let Some(l) = t.lines.get(h.1) {
                    let c = if k == self.find.cur { Color32::from_rgba_unmultiplied(255, 130, 0, 130) } else { Color32::from_rgba_unmultiplied(255, 215, 0, 95) };
                    painter.add(Shape::convex_polygon(paint::quad(l.m.then(to_screen), l.em_rect(h.2, h.3)), c, Stroke::NONE));
                }
            }
        }
        if let Some((u, a, b)) = self.text_sel
            && u == uid
        {
            let t = self.page_text(&p);
            for (l, a, b) in Self::span(&t, p, a, b) {
                let l = &t.lines[l];
                painter.add(Shape::convex_polygon(paint::quad(l.m.then(to_screen), l.em_rect(a, b)), Color32::from_rgba_unmultiplied(40, 130, 220, 80), Stroke::NONE));
            }
        }

        if self.panning {
            return self.typing(ui, p, r, z);
        }
        if resp.drag_started() || resp.clicked() || resp.secondary_clicked() {
            self.pages_focused = false;
            self.sel.clear();
            // Clicking away finishes typing. With tools that add things, that is all the click
            // does; otherwise it also acts on whatever was clicked, such as the next form box.
            if self.editing.is_some() {
                self.commit();
                let on_field = now.is_some_and(|q| self.field_at(p, r, z, q).is_some());
                if resp.clicked() && !on_field && !matches!(self.tool, Tool::Select | Tool::EditText) {
                    self.obj = None;
                    return;
                }
            }
        }

        // Form boxes also respond while a text tool is active.
        if resp.clicked()
            && matches!(self.tool, Tool::EditText | Tool::Text | Tool::Check | Tool::Cross)
            && let Some(f) = now.and_then(|q| self.field_at(p, r, z, q))
            // The mark tools tick real check boxes, but still draw over anything else.
            && (matches!(self.tool, Tool::EditText | Tool::Text) || matches!(f.kind, FieldKind::Check | FieldKind::Radio))
        {
            self.click_field(p, f);
            self.typing(ui, p, r, z);
            return;
        }

        match self.tool {
            Tool::Select => self.select_input(ui, &painter, p, r, z, &resp),
            Tool::EditText => {
                let t = self.page_text(&p);
                let at = hover.and_then(|q| {
                    let v = view(q);
                    let u = p.to_user().at(v[0] as f64, v[1] as f64);
                    let hit = Self::char_at(&t, u)?;
                    (hit.2 < 2.0).then_some(hit.0)
                });
                let busy = self.editing.as_ref().filter(|e| e.uid == uid).map(|e| e.target.clone());
                for (i, l) in t.lines.iter().enumerate() {
                    if l.hidden || busy == Some(Target::Line(i)) {
                        continue;
                    }
                    let mut q = l.em_rect(0, l.xs.len());
                    if let Some(e) = p.edits.get(&i) {
                        q[2] = q[2].max(l.font_width(&e.text) * e.scale);
                    }
                    let q = paint::quad(l.m.then(to_screen), q);
                    if at == Some(i) {
                        let c = if l.editable { ACCENT } else { Color32::from_gray(140) };
                        painter.add(Shape::convex_polygon(q, c.gamma_multiply(0.12), Stroke::new(1.5, c)));
                    } else if l.editable {
                        painter.add(Shape::closed_line(q, Stroke::new(0.6, ACCENT.gamma_multiply(0.45))));
                    }
                }
                if at.is_some() {
                    ui.ctx().set_cursor_icon(CursorIcon::Text);
                }
                // Dragging a line moves it; it's written to the page on release.
                if resp.drag_started() {
                    self.drag = Drag::None;
                    let from = view(origin.or(now).unwrap_or_default());
                    let u = p.to_user().at(from[0] as f64, from[1] as f64);
                    if let Some(i) = Self::char_at(&t, u).filter(|h| h.2 < 2.0).map(|h| h.0).filter(|i| t.lines[*i].editable && !t.lines[*i].hidden) {
                        self.edit_line(p, i, &t.lines[i].text);
                        self.drag = Drag::Line(from);
                    }
                }
                if let (Drag::Line(last), Some(q)) = (self.drag.clone(), now) {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    let v = view(q);
                    self.shift_line(p, v[0] - last[0], v[1] - last[1]);
                    self.drag = Drag::Line(v);
                    if resp.drag_stopped() {
                        self.drag = Drag::None;
                        self.commit();
                    }
                }
                if resp.clicked() {
                    match at {
                        Some(i) if t.lines[i].editable && !t.lines[i].hidden => {
                            self.edit_line(p, i, &t.lines[i].text);
                        }
                        Some(i) if t.lines[i].hidden => self.say("This page is a scan, so its letters are part of a picture. Use Cover, then Add text."),
                        Some(_) => self.say("This text is part of an embedded graphic. Use Cover, then Add text."),
                        None if t.lines.is_empty() => self.say("There is no text on this page to edit. It may be a scan or a picture."),
                        None => {}
                    }
                }
            }
            Tool::Text => {
                if hover.is_some() {
                    ui.ctx().set_cursor_icon(CursorIcon::Text);
                }
                let text_at = |a: &App, q: Pos2| a.hit(p, r, z, q).filter(|id| p.objs.iter().any(|o| o.id == *id && matches!(o.kind, Kind::Text { .. })));
                // Dragging text that was added earlier moves it.
                if resp.drag_started() {
                    self.drag = Drag::None;
                    if let Some(o) = origin.or(now)
                        && let Some(id) = text_at(self, o)
                    {
                        self.obj = Some((uid, id));
                        self.drag = Drag::Move { last: view(o), moved: false };
                    }
                }
                if let (Drag::Move { .. }, Some(q)) = (&self.drag, now) {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    self.drag_obj(p, r, z, q);
                }
                if resp.drag_stopped() {
                    self.drag = Drag::None;
                }
                if resp.clicked() && let Some(q) = now {
                    // Clicking existing added text edits it instead of stacking more on top.
                    if let Some(id) = text_at(self, q) {
                        self.obj = Some((uid, id));
                        self.edit_obj(uid, id);
                    } else {
                        let v = view(q);
                        let (size, font) = (self.size, self.font);
                        let y = v[1] - size * 0.6;
                        let kind = Kind::Text { text: String::new(), size, font };
                        let id = self.add_obj(uid, kind, [v[0], y, v[0], y], self.color(Tool::Text), 0.0);
                        self.obj = Some((uid, id));
                        self.edit_obj(uid, id);
                    }
                }
            }
            t @ (Tool::Check | Tool::Cross) => {
                // Placed on press-and-release even if the hand moved a little.
                let at = if resp.clicked() { now } else if resp.drag_stopped() { origin.or(now) } else { None };
                if let Some(q) = at {
                    let (k, w) = self.mark(t, view(q));
                    self.snap();
                    self.add_obj(uid, k, [0.0; 4], self.color(t), w);
                } else if let Some(q) = hover {
                    // Show what a click would add.
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                    let (kind, width) = self.mark(t, view(q));
                    let o = Obj { id: 0, rot: p.total_rot(), rect: [0.0; 4], kind, color: self.color(t), width };
                    let mut faint = painter.with_clip_rect(r.intersect(ui.clip_rect()));
                    faint.set_opacity(0.4);
                    paint::obj(&faint, &mut self.pics, &o, paint::screen_map(p, o.rot, r, z));
                }
            }
            t => {
                if hover.is_some() {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                }
                let clampv = |v: [f32; 2]| {
                    let (w, h) = p.size();
                    [v[0].clamp(0.0, w as f32), v[1].clamp(0.0, h as f32)]
                };
                let Some(q) = now else { return };
                if t == Tool::Pen && resp.clicked() {
                    self.snap();
                    self.add_obj(uid, Kind::Ink { strokes: vec![vec![view(q)]], arrow: false }, [0.0; 4], self.color(t), self.width);
                    return;
                }
                if resp.drag_started() {
                    let o = view(origin.unwrap_or(q));
                    self.drag = if t == Tool::Pen { Drag::Draw(vec![o]) } else { Drag::Rect(o, o) };
                    if t == Tool::Highlight {
                        let txt = self.page_text(&p);
                        let u = p.to_user().at(o[0] as f64, o[1] as f64);
                        if Self::char_at(&txt, u).is_some_and(|c| c.2 < 4.0) {
                            self.drag = Drag::Text(o, o);
                        }
                    }
                }
                if !resp.dragged() && !resp.drag_stopped() {
                    return;
                }
                let v = clampv(view(q));
                let shift = ui.input(|i| i.modifiers.shift);
                match &mut self.drag {
                    Drag::Draw(pts) => {
                        if pts.last().is_none_or(|l| (l[0] - v[0]).hypot(l[1] - v[1]) > 0.6 / z.min(1.5)) {
                            pts.push(v);
                        }
                    }
                    Drag::Rect(_, b) | Drag::Text(_, b) => *b = v,
                    _ => {}
                }
                let color = self.color(if t == Tool::Highlight && self.ink > 0 { Tool::Line } else { t });
                let line = |a: [f32; 2], mut b: [f32; 2]| {
                    if shift {
                        // Snap to 45°.
                        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                        let k = (dy.atan2(dx) / std::f32::consts::FRAC_PI_4).round() * std::f32::consts::FRAC_PI_4;
                        let l = dx.hypot(dy);
                        b = [a[0] + l * k.cos(), a[1] + l * k.sin()];
                    }
                    Kind::Ink { strokes: vec![vec![a, b]], arrow: t == Tool::Arrow }
                };
                let made: Vec<(Kind, [f32; 4])> = match &self.drag {
                    Drag::Draw(p) => vec![(Kind::Ink { strokes: vec![p.clone()], arrow: false }, [0.0; 4])],
                    Drag::Text(a, b) => {
                        let (a, b) = (*a, *b);
                        let txt = self.page_text(&p);
                        let inv = p.to_user().inv();
                        Self::span(&txt, p, a, b)
                            .into_iter()
                            .map(|(l, a, b)| {
                                let l = &txt.lines[l];
                                let mut r = l.em_rect(a, b);
                                let kind = match self.ink {
                                    0 => Kind::Highlight,
                                    1 => {
                                        (r[1], r[3]) = (-0.17, -0.10);
                                        Kind::Box { filled: true }
                                    }
                                    _ => {
                                        (r[1], r[3]) = (0.25, 0.32);
                                        Kind::Box { filled: true }
                                    }
                                };
                                (kind, l.m.then(inv).bbox(r).map(|v| v as f32))
                            })
                            .collect()
                    }
                    Drag::Rect(..) if t == Tool::Highlight && self.ink > 0 => vec![],
                    Drag::Rect(a, b) => {
                        let k = match t {
                            Tool::Line | Tool::Arrow => line(*a, *b),
                            Tool::Highlight => Kind::Highlight,
                            Tool::Box => Kind::Box { filled: false },
                            Tool::Cover => Kind::Cover,
                            _ => Kind::Redact,
                        };
                        vec![(k, norm(*a, *b))]
                    }
                    _ => vec![],
                };
                if resp.drag_stopped() {
                    self.drag = Drag::None;
                    let ok = |k: &Kind, r: &[f32; 4]| matches!(k, Kind::Ink { .. }) || (r[2] - r[0] > 1.5 && r[3] - r[1] > 1.5) || (self.ink > 0 && t == Tool::Highlight);
                    let made: Vec<_> = made.into_iter().filter(|(k, r)| ok(k, r)).collect();
                    if !made.is_empty() {
                        self.snap();
                        for (k, r) in made {
                            self.add_obj(uid, k, r, color, self.width);
                        }
                    }
                } else {
                    let clip = painter.with_clip_rect(r.intersect(ui.clip_rect()));
                    for (kind, rect) in made {
                        let o = Obj { id: 0, rot: p.total_rot(), rect, kind, color, width: self.width };
                        paint::obj(&clip, &mut self.pics, &o, paint::screen_map(p, o.rot, r, z));
                    }
                }
            }
        }
        self.typing(ui, p, r, z);
    }

    fn field_at(&mut self, p: &PageState, r: Rect, z: f32, q: Pos2) -> Option<Field> {
        let u = p.to_user().at(((q.x - r.min.x) / z) as f64, ((q.y - r.min.y) / z) as f64);
        let inside = |f: &&Field| u.0 >= f.rect[0] && u.0 <= f.rect[2] && u.1 >= f.rect[1] && u.1 <= f.rect[3];
        self.form(&p.src, p.idx).iter().find(inside).cloned()
    }

    fn click_field(&mut self, p: &PageState, f: Field) {
        // Typing in another box may have just been committed, so look at the live page.
        let live = self.page(p.uid).and_then(|p| p.fields.get(&f.widget).cloned());
        let value = live.unwrap_or(f.value.clone());
        match f.kind {
            FieldKind::Check => {
                let v = if value == "Off" { f.on.clone() } else { "Off".into() };
                self.set_field(p.uid, &f, v);
            }
            FieldKind::Radio => {
                if value != f.on {
                    self.set_field(p.uid, &f, f.on.clone());
                }
            }
            _ => {
                self.editing = Some(Editing {
                    uid: p.uid,
                    target: Target::Field(Field_(f)),
                    buf: value.clone(),
                    before: value,
                    fresh: true,
                    scale: 1.0,
                    color: None,
                    shift: [0.0; 2],
                });
            }
        }
    }

    /// Tab and Shift+Tab: the next or previous box that takes typing.
    fn next_field(&mut self, p: &PageState, from: &Field, back: bool) {
        let form = self.form(&p.src, p.idx);
        let v: Vec<&Field> = form.iter().filter(|f| matches!(f.kind, FieldKind::Text { .. } | FieldKind::Choice)).collect();
        if let Some(i) = v.iter().position(|f| f.widget == from.widget) {
            let n = v.len();
            let f = v[if back { i + n - 1 } else { i + 1 } % n].clone();
            self.click_field(p, f);
            self.ctx.request_repaint();
        }
    }

    /// Carry the selected object along with the pointer.
    fn drag_obj(&mut self, p: &PageState, r: Rect, z: f32, q: Pos2) {
        let Drag::Move { last, moved } = self.drag.clone() else { return };
        if !moved {
            self.snap();
        }
        let v = [(q.x - r.min.x) / z, (q.y - r.min.y) / z];
        self.nudge(p, v[0] - last[0], v[1] - last[1]);
        self.drag = Drag::Move { last: v, moved: true };
    }

    /// Move the selected object by a distance on the page as shown.
    fn nudge(&mut self, p: &PageState, dx: f32, dy: f32) {
        let Some((u, id)) = self.obj else { return };
        let Some(rot) = p.objs.iter().find(|o| o.id == id).map(|o| o.rot) else { return };
        let inv = p.to_user().then(view_to_user(p.crop(), rot).inv());
        let (a, b) = (inv.at(0.0, 0.0), inv.at(dx as f64, dy as f64));
        if let Some(o) = self.obj_mut(u, id) {
            o.translate((b.0 - a.0) as f32, (b.1 - a.1) as f32);
        }
    }

    fn hit(&self, p: &PageState, r: Rect, z: f32, q: Pos2) -> Option<u64> {
        p.objs
            .iter()
            .rev()
            .find(|o| {
                let m = paint::screen_map(p, o.rot, r, z);
                if let Kind::Ink { strokes, .. } = &o.kind {
                    let near = 5.0 + o.width * z / 2.0;
                    return strokes.iter().any(|s| {
                        let v: Vec<Pos2> = s.iter().map(|a| paint::at(m, a[0], a[1])).collect();
                        v.windows(2).any(|w| seg_dist(q, w[0], w[1]) < near) || v.first().is_some_and(|a| a.distance(q) < near)
                    });
                }
                let sr = paint::screen_rect(m, o.rect);
                if matches!(o.kind, Kind::Box { filled: false }) {
                    return sr.expand(5.0).contains(q) && !sr.shrink(5.0 + o.width * z / 2.0).contains(q);
                }
                sr.expand(2.0).contains(q)
            })
            .map(|o| o.id)
    }

    fn select_input(&mut self, ui: &mut egui::Ui, painter: &egui::Painter, p: &PageState, r: Rect, z: f32, resp: &egui::Response) {
        let uid = p.uid;
        let view = |q: Pos2| [(q.x - r.min.x) / z, (q.y - r.min.y) / z];
        let to_screen = p.to_user().inv().then(M([z as f64, 0.0, 0.0, z as f64, r.min.x as f64, r.min.y as f64]));
        let form = self.form(&p.src, p.idx);
        let mut on_field = None;
        for f in form.iter() {
            let fr = to_screen.bbox(f.rect);
            let fr = Rect::from_min_max(pos2(fr[0] as f32, fr[1] as f32), pos2(fr[2] as f32, fr[3] as f32));
            painter.rect_filled(fr, 0.0, Color32::from_rgba_unmultiplied(60, 130, 230, 28));
            if resp.hover_pos().is_some_and(|q| fr.contains(q)) {
                painter.rect_stroke(fr, 0.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
                on_field = Some(f.clone());
            }
        }
        let mut on_link = None;
        if on_field.is_none() && let Some(q) = resp.hover_pos() {
            let links = self.page_links(&p.src, p.idx);
            for (lr, to) in links.iter() {
                let b = to_screen.bbox(*lr);
                let lr = Rect::from_min_max(pos2(b[0] as f32, b[1] as f32), pos2(b[2] as f32, b[3] as f32));
                if lr.contains(q) {
                    on_link = Some((lr, to.clone()));
                }
            }
        }
        // Selection frame and handle.
        let mut handle = None;
        if let Some((u, id)) = self.obj
            && u == uid
            && let Some(o) = p.objs.iter().find(|o| o.id == id)
        {
            let m = paint::screen_map(p, o.rot, r, z);
            let sr = paint::screen_rect(m, o.rect).expand(3.0);
            painter.rect_stroke(sr, 0.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside);
            let c = paint::at(m, o.rect[2], o.rect[3]);
            let c = pos2(if c.x > sr.center().x { sr.max.x } else { sr.min.x }, if c.y > sr.center().y { sr.max.y } else { sr.min.y });
            let h = Rect::from_center_size(c, vec2(10.0, 10.0));
            painter.rect(h, 2.0, Color32::WHITE, Stroke::new(1.5, ACCENT), StrokeKind::Inside);
            handle = Some((h.expand(4.0), m));
        }
        let over = resp.hover_pos().and_then(|q| self.hit(p, r, z, q));
        if resp.hover_pos().is_some_and(|q| handle.as_ref().is_some_and(|h| h.0.contains(q))) {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
        } else if over.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::Move);
        } else if on_field.is_some() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        } else if let Some(q) = resp.hover_pos() {
            let v = view(q);
            let t = self.page_text(&p);
            if Self::char_at(&t, p.to_user().at(v[0] as f64, v[1] as f64)).is_some_and(|c| c.2 < 1.0) {
                ui.ctx().set_cursor_icon(CursorIcon::Text);
            }
        }

        if resp.double_clicked()
            && let Some(id) = over
        {
            self.obj = Some((uid, id));
            self.edit_obj(uid, id);
            return;
        }
        if over.is_none() && let Some((lr, to)) = &on_link {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            painter.rect_stroke(*lr, 2.0, Stroke::new(1.0, ACCENT), StrokeKind::Outside);
            let tip = match to {
                LinkTo::Page(_) => "Go to this page".to_string(),
                LinkTo::Web(u) => u.clone(),
            };
            resp.clone().on_hover_text_at_pointer(tip);
        }
        if resp.clicked() {
            self.text_sel = None;
            self.obj = over.map(|id| (uid, id));
            if let (None, None, Some((_, to))) = (over, &on_field, on_link) {
                match to {
                    LinkTo::Page(i) => self.go_to(&p.src, i),
                    LinkTo::Web(u) => self.dialog = Some(Dialog::Link(u)),
                }
            }
            if let (None, Some(f)) = (over, on_field) {
                self.click_field(p, f);
            }
        }
        if resp.drag_started()
            && let Some(o) = ui.input(|i| i.pointer.press_origin())
        {
            self.text_sel = None;
            if let Some((h, _)) = &handle
                && h.contains(o)
            {
                self.snap();
                self.drag = Drag::Resize;
            } else if let Some(id) = self.hit(p, r, z, o) {
                self.obj = Some((uid, id));
                self.drag = Drag::Move { last: view(o), moved: false };
            } else if let Some(f) = self.field_at(p, r, z, o) {
                // The mouse slipped a little during the click; it still means "this box".
                self.obj = None;
                self.drag = Drag::None;
                self.click_field(p, f);
            } else {
                self.obj = None;
                self.drag = Drag::Text(view(o), view(o));
            }
        }
        if let Some(q) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
            match self.drag.clone() {
                Drag::Move { .. } => self.drag_obj(p, r, z, q),
                Drag::Resize => {
                    if let (Some((u, id)), Some((_, m))) = (self.obj, handle) {
                        let (x, y) = m.inv().at(q.x as f64, q.y as f64);
                        if let Some(o) = self.obj_mut(u, id) {
                            o.resize(x as f32, y as f32);
                        }
                    }
                }
                Drag::Text(a, _) => {
                    self.drag = Drag::Text(a, view(q));
                    self.text_sel = Some((uid, a, view(q)));
                }
                _ => {}
            }
        }
        if resp.drag_stopped() {
            self.drag = Drag::None;
        }
        if resp.secondary_clicked() {
            self.obj = over.map(|id| (uid, id));
        }
        let (on_obj, on_text) = (self.obj.is_some_and(|o| o.0 == uid), self.text_sel.is_some_and(|s| s.0 == uid));
        if on_obj || on_text {
            resp.context_menu(|ui| {
                ui.set_min_width(130.0);
                if ui.add(egui::Button::new("Copy").shortcut_text("Ctrl+C")).clicked() && !self.copy_obj() {
                    self.copy();
                }
                if on_obj && ui.add(egui::Button::new("Cut").shortcut_text("Ctrl+X")).clicked() && self.copy_obj() {
                    self.delete_obj();
                }
                if on_obj && ui.add(egui::Button::new("Delete").shortcut_text("Del")).clicked() {
                    self.delete_obj();
                }
            });
        }
    }

    /// The text box shown in place while typing.
    fn typing(&mut self, ui: &mut egui::Ui, p: &PageState, r: Rect, z: f32) {
        let Some(mut e) = self.editing.take() else { return };
        if e.uid != p.uid {
            self.editing = Some(e);
            return;
        }
        let id = egui::Id::unique("typing");
        let (pos, font, px, color, min_w, multi, fill, base): (Pos2, StdFont, f32, [u8; 3], f32, bool, Color32, Option<f32>);
        match &e.target {
            Target::Obj(oid) => {
                let Some(o) = p.objs.iter().find(|o| o.id == *oid) else {
                    // Just added: `p` is this frame's older copy, so show it from the next one.
                    if self.page(e.uid).is_some_and(|p| p.objs.iter().any(|o| o.id == *oid)) {
                        self.editing = Some(e);
                        ui.ctx().request_repaint();
                    }
                    return;
                };
                let Kind::Text { size, font: f, .. } = &o.kind else { return };
                let m = paint::screen_map(p, o.rot, r, z);
                let sr = paint::screen_rect(m, o.rect);
                (pos, font, px, color, min_w, multi, fill) = (sr.min, *f, size * z, o.color, 40.0, true, Color32::TRANSPARENT);
                base = Some(sr.min.y + f.ascent() as f32 * px);
            }
            Target::Line(i) => {
                let t = self.page_text(&p);
                let Some(l) = t.lines.get(*i) else { return };
                let to_screen = p.to_user().inv().then(M([z as f64, 0.0, 0.0, z as f64, r.min.x as f64, r.min.y as f64]));
                let m = l.m.then(M([1.0, 0.0, 0.0, 1.0, e.shift[0], e.shift[1]])).then(to_screen);
                let b = m.bbox(l.em_rect(0, l.xs.len()));
                let c = e.color.unwrap_or(l.color());
                // Show light text on a dark box, dark text on a light one.
                let lum = c[0] as f32 * 0.3 + c[1] as f32 * 0.6 + c[2] as f32 * 0.1;
                let bg = if lum > 170.0 { Color32::from_gray(50) } else { Color32::WHITE };
                if e.shift != [0.0; 2] {
                    // The page picture still has the text in its old place.
                    let mut old = l.em_rect(0, l.xs.len());
                    old[2] = old[2].max(l.font_width(&e.before) * e.scale);
                    ui.painter().with_clip_rect(r.intersect(ui.clip_rect())).add(Shape::convex_polygon(paint::quad(l.m.then(to_screen), old), bg, Stroke::NONE));
                }
                let upright = m.0[1].abs() < 1e-3 * m.0[0].abs() && m.0[0] > 0.0;
                (pos, font, color, multi, fill) = (pos2(b[0] as f32, b[1] as f32), l.font().std, c, false, bg);
                px = ((m.0[2].hypot(m.0[3]) * e.scale) as f32).max(if upright { 1.0 } else { 12.0 });
                min_w = if upright { (b[2] - b[0]) as f32 + 50.0 } else { 260.0 };
                base = upright.then_some(m.0[5] as f32);
            }
            Target::Field(f) => {
                let b = p.to_user().inv().then(M([z as f64, 0.0, 0.0, z as f64, r.min.x as f64, r.min.y as f64])).bbox(f.0.rect);
                let h = (b[3] - b[1]) as f32;
                multi = f.0.kind == FieldKind::Text { multiline: true };
                px = if multi { 11.0 * z } else { (h * 0.68).clamp(8.0, 12.0 * z.max(1.0)) };
                (pos, font, color, min_w, fill, base) = (pos2(b[0] as f32, b[1] as f32), StdFont::SANS, [0; 3], (b[2] - b[0]) as f32, Color32::WHITE, None);
            }
        }
        let fid = paint::font_id(ui.ctx(), font, px);
        let lay = |ui: &egui::Ui, s: &str| {
            let mut j = egui::text::LayoutJob::default();
            let f = egui::TextFormat { line_height: Some(px * LINE_HEIGHT as f32), ..egui::TextFormat::simple(fid.clone(), c32(color)) };
            j.append(s, 0.0, f);
            j.wrap.max_width = f32::INFINITY;
            ui.fonts_mut(|x| x.layout_job(j))
        };
        let g = lay(ui, if e.buf.is_empty() { "x" } else { &e.buf });
        // Frame margin plus its outline.
        let pad = vec2(5.5, 3.5);
        // Line the box up so letters sit exactly where they will end up on the page.
        let y = base.map_or(pos.y, |b| b - paint::baseline(&g));
        let w = (g.size().x + px * 0.8).max(min_w);
        let mut choice = None;
        // Form boxes belong where they are; other text gets a border to drag it by.
        let movable = !matches!(e.target, Target::Field(_));
        let (edge, top) = if movable { (7, 15) } else { (0, 0) };
        let area = egui::Area::new(egui::Id::unique("typing-area"))
            .fixed_pos(pos2(pos.x, y) - pad - vec2(edge as f32, top as f32))
            .constrain(false)
            .order(egui::Order::Middle)
            .show(ui.ctx(), |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(self.canvas_clip(ui)));
                let shown = ui.scope(|ui| {
                if movable {
                    let tab = Rect::from_min_size(ui.max_rect().min + vec2(edge as f32, 0.0), vec2(34.0, top as f32));
                    ui.painter().rect_filled(tab, egui::CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, ACCENT);
                    for i in 0..8 {
                        let at = tab.center() + vec2(((i % 4) as f32 - 1.5) * 5.0, if i < 4 { -2.5 } else { 2.5 });
                        ui.painter().circle_filled(at, 1.2, Color32::WHITE);
                    }
                }
                egui::Frame::NONE.outer_margin(egui::Margin { left: edge, right: edge, top, bottom: edge }).show(ui, |ui| {
                egui::Frame::NONE.fill(fill).stroke(Stroke::new(1.5, ACCENT)).inner_margin(egui::Margin::symmetric(4, 2)).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    let mut layouter = |ui: &egui::Ui, s: &dyn egui::TextBuffer, _: f32| lay(ui, s.as_str());
                    let te = if multi { egui::TextEdit::multiline(&mut e.buf) } else { egui::TextEdit::singleline(&mut e.buf) };
                    let resp = te
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .margin(0)
                        .desired_width(w)
                        .desired_rows(1)
                        .clip_text(false)
                        .font(fid.clone())
                        .layouter(&mut layouter)
                        .show(ui)
                        .response;
                    if let Target::Field(f) = &e.target {
                        for o in &f.0.options {
                            if ui.selectable_label(e.buf == *o, RichText::new(o).color(Color32::BLACK)).clicked() {
                                choice = Some(o.clone());
                            }
                        }
                    }
                    resp
                }).inner
                }).inner
                });
                let (resp, all) = (shown.inner, shown.response.rect);
                // The tab and each edge are targets of their own, so a grab that lands close
                // to the letters isn't mistaken for selecting them.
                let border = movable.then(|| {
                    let (e, t) = (edge as f32, top as f32);
                    let x = Rect::from_min_max(all.min + vec2(0.0, t), all.max);
                    [
                        Rect::from_min_size(all.min + vec2(e, 0.0), vec2(34.0, t)),
                        Rect::from_min_max(x.min - vec2(0.0, e), pos2(x.min.x + e, x.max.y)),
                        Rect::from_min_max(pos2(x.max.x - e, x.min.y - e), x.max),
                        Rect::from_min_max(pos2(x.min.x, x.max.y - e), x.max),
                        Rect::from_min_max(pos2(x.min.x + e + 34.0, x.min.y - e), pos2(x.max.x, x.min.y)),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, r)| ui.interact(r, egui::Id::unique(("grab", i)), Sense::click_and_drag()))
                    .reduce(|a, b| a.union(b))
                    .unwrap()
                });
                (resp, border)
            });
        let (resp, border) = area.inner;
        if let Some(border) = border {
            if border.hovered() || border.dragged() {
                ui.ctx().set_cursor_icon(if border.dragged() { CursorIcon::Grabbing } else { CursorIcon::Grab });
            }
            // A box that is still new isn't in the undo history until it has text.
            if border.drag_started() && matches!(e.target, Target::Obj(_)) && !e.before.is_empty() {
                self.snap();
            }
            let d = border.drag_delta() / z;
            if border.dragged() && d != egui::Vec2::ZERO {
                if let Target::Obj(id) = e.target {
                    self.obj = Some((e.uid, id));
                    self.nudge(p, d.x, d.y);
                } else {
                    self.editing = Some(e);
                    self.shift_line(p, d.x, d.y);
                    let Some(back) = self.editing.take() else { return };
                    e = back;
                }
                ui.ctx().request_repaint();
            }
            if border.clicked() || border.drag_stopped() {
                resp.request_focus();
            }
        }
        if e.fresh {
            resp.request_focus();
            let mut st = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            let end = egui::text::CCursor::new(e.buf.chars().count());
            st.cursor.set_char_range(Some(egui::text::CCursorRange::one(end)));
            egui::TextEdit::store_state(ui.ctx(), id, st);
            e.fresh = false;
        }
        let (esc, enter) = ui.input(|i| (i.key_pressed(K::Escape), i.key_pressed(K::Enter)));
        let tab = match &e.target {
            Target::Field(f) if ui.input(|i| i.key_pressed(K::Tab)) => Some(f.0.clone()),
            _ => None,
        };
        if let Some(f) = tab {
            let back = ui.input(|i| i.modifiers.shift);
            self.editing = Some(e);
            self.commit();
            self.next_field(p, &f, back);
        } else if let Some(c) = choice {
            e.buf = c;
            self.editing = Some(e);
            self.commit();
        } else if esc {
            let keep = matches!(e.target, Target::Obj(_));
            // For added text, Esc just stops typing; for existing content it cancels.
            if !keep {
                e.buf = e.before.clone();
                e.shift = [0.0; 2];
                if let Target::Line(i) = e.target {
                    let was = p.edits.get(&i);
                    e.scale = was.map_or(1.0, |w| w.scale);
                    e.color = was.and_then(|w| w.color);
                }
            }
            self.editing = Some(e);
            self.commit();
        } else if enter && !multi {
            self.editing = Some(e);
            self.commit();
        } else {
            self.editing = Some(e);
        }
    }

    fn canvas_clip(&self, ui: &egui::Ui) -> Rect {
        ui.data(|d| d.get_temp(egui::Id::unique("canvas"))).unwrap_or(Rect::EVERYTHING)
    }

    fn find_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut self.find.query).hint_text("Find in document").desired_width(240.0));
            if std::mem::take(&mut self.find.focus) {
                r.request_focus();
            }
            if r.changed() {
                self.find.hits.clear();
                self.find.next_page = 0;
                self.find.cur = 0;
                self.find.jump = true;
            }
            let n = self.find.hits.len();
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(K::Enter));
            let back = ui.input(|i| i.modifiers.shift);
            let mut step = 0i64;
            if enter {
                step = if back { -1 } else { 1 };
                r.request_focus();
            }
            if ui.add_enabled(n > 0, egui::Button::new("Previous")).clicked() {
                step = -1;
            }
            if ui.add_enabled(n > 0, egui::Button::new("Next")).clicked() {
                step = 1;
            }
            if n > 0 && step != 0 {
                self.find.cur = (self.find.cur as i64 + step).rem_euclid(n as i64) as usize;
                self.jump();
            }
            let done = self.doc.as_ref().is_none_or(|d| self.find.next_page >= d.pages.len());
            if !self.find.query.trim().is_empty() {
                ui.label(match (n, done) {
                    (0, true) => "No matches".into(),
                    (0, false) => "Searching…".into(),
                    _ => format!("{} of {n}", self.find.cur + 1),
                });
            }
            if ui.button("Close").clicked() || (r.has_focus() && ui.input(|i| i.key_pressed(K::Escape))) {
                self.find.open = false;
            }
        });
        if self.find.jump && !self.find.hits.is_empty() {
            self.find.jump = false;
            self.jump();
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.dialog.take() else { return };
        let mut keep = true;
        let mut then: Option<Box<dyn FnOnce(&mut App)>> = None;
        let enter = ctx.input(|i| i.key_pressed(K::Enter));
        let esc = ctx.input(|i| i.key_pressed(K::Escape));
        egui::Modal::new(egui::Id::unique("dialog")).show(ctx, |ui| {
            ui.set_width(if matches!(d, Dialog::Sign { .. }) { 460.0 } else { 380.0 });
            ui.spacing_mut().item_spacing.y = 10.0;
            match &mut d {
                Dialog::Error(e) => {
                    ui.label(e.as_str());
                    if ui.button("OK").clicked() || enter || esc {
                        keep = false;
                    }
                }
                Dialog::Keys => {
                    ui.heading("Keyboard shortcuts");
                    egui::ScrollArea::vertical().max_height(430.0).show(ui, |ui| {
                        egui::Grid::new("keys").num_columns(2).striped(true).spacing(vec2(18.0, 6.0)).min_col_width(130.0).show(ui, |ui| {
                            for (k, what) in [
                                ("Ctrl+O", "Open"), ("Ctrl+S", "Save"), ("Ctrl+Shift+S", "Save as"), ("Ctrl+P", "Print"),
                                ("Ctrl+Z, Ctrl+Y", "Undo, redo"), ("Ctrl+C, X, V", "Copy, cut, paste"), ("Ctrl+A", "Select all text on the page"),
                                ("Ctrl+F", "Find"), ("Ctrl+G", "Go to page"), ("Ctrl+0, Ctrl+1", "Fit width, 100%"), ("Ctrl+wheel", "Zoom"),
                                ("Middle button, or Space+drag", "Move the page around"), ("Arrow keys", "Scroll, or nudge what's selected"),
                                ("Delete", "Delete what's selected"), ("Esc", "Cancel, or back to Select"), ("Shift while drawing", "Straight lines"),
                            ] {
                                ui.strong(k);
                                ui.label(what);
                                ui.end_row();
                            }
                            for (t, name, _) in Tool::ALL {
                                ui.strong(t.key().name());
                                ui.label(name);
                                ui.end_row();
                            }
                        });
                    });
                    if ui.button("Close").clicked() || esc || enter {
                        keep = false;
                    }
                }
                Dialog::Link(url) => {
                    ui.heading("Open this link?");
                    ui.label("It opens outside PDF Editor. Check that you trust the address:");
                    ui.add(egui::Label::new(RichText::new(url.as_str()).monospace()).wrap_mode(egui::TextWrapMode::Wrap));
                    ui.horizontal(|ui| {
                        if ui.button("Open link").clicked() {
                            crate::open_link(url);
                            keep = false;
                        }
                        if ui.button("Copy address").clicked() {
                            ui.ctx().copy_text(url.clone());
                            keep = false;
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                    });
                }
                Dialog::Lock { a, b } => {
                    ui.heading("Password");
                    let (old, restricted, lock) = self.doc.as_ref().map_or((false, false, Lock::Keep), |d| (d.base.was_encrypted, d.base.restricted(), d.lock.clone()));
                    let on = matches!(lock, Lock::Password(_)) || (old && lock == Lock::Keep);
                    if restricted {
                        ui.label("Whoever protected this PDF doesn't allow changes to its security. Copies you save stay protected the same way.");
                        if ui.button("Close").clicked() || esc || enter {
                            keep = false;
                        }
                        return;
                    }
                    ui.label(if on { "This PDF needs a password to open. Type a new one to change it." } else { "Anyone opening the saved PDF will need this password. It can't be recovered if you forget it." });
                    let r = ui.add(egui::TextEdit::singleline(a).password(true).hint_text("New password").char_limit(120).desired_width(f32::INFINITY));
                    ui.add(egui::TextEdit::singleline(b).password(true).hint_text("Same password again").char_limit(120).desired_width(f32::INFINITY));
                    if ui.memory(|m| m.focused().is_none()) && a.is_empty() {
                        r.request_focus();
                    }
                    let same = a == b;
                    if !same && !b.is_empty() {
                        ui.colored_label(ui.visuals().error_fg_color, "The two passwords don't match.");
                    }
                    ui.horizontal(|ui| {
                        let ok = same && !a.is_empty();
                        let mut set = None;
                        if ui.add_enabled(ok, egui::Button::new("Set password")).clicked() || (enter && ok) {
                            set = Some((Lock::Password(a.clone()), "The password takes effect when you save."));
                        }
                        if on && ui.button("Remove password").clicked() {
                            set = Some((if old { Lock::Remove } else { Lock::Keep }, "The password will be gone once you save."));
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                        if let Some((l, note)) = set {
                            keep = false;
                            then = Some(Box::new(move |app| {
                                if let Some(d) = &mut app.doc {
                                    d.lock = l;
                                    d.dirty = true;
                                    d.edits += 1;
                                }
                                app.say(note);
                            }));
                        }
                    });
                }
                Dialog::Numbers { style, place, first } => {
                    ui.heading("Add page numbers");
                    let n = self.doc.as_ref().map_or(0, |d| d.pages.len());
                    ui.label(if self.sel.len() > 1 { format!("To the {} selected pages.", self.sel.len()) } else { format!("To all {n} pages. To number only some, select them in the page list first.") });
                    egui::Grid::new("numbers").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                        ui.label("Looks like");
                        ui.horizontal(|ui| {
                            for (i, t) in ["1", "Page 1", "Page 1 of 9"].iter().enumerate() {
                                ui.selectable_value(style, i, *t);
                            }
                        });
                        ui.end_row();
                        for (row, name) in [(0, "Bottom"), (3, "Top")] {
                            ui.label(name);
                            ui.horizontal(|ui| {
                                for (i, t) in ["Left", "Center", "Right"].iter().enumerate() {
                                    ui.selectable_value(place, row + i, *t);
                                }
                            });
                            ui.end_row();
                        }
                        ui.label("Start at");
                        ui.add(egui::DragValue::new(first).range(1..=99999).speed(0.1));
                        ui.end_row();
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Add").clicked() || enter {
                            keep = false;
                            let (s, p, f) = (*style, *place, *first);
                            then = Some(Box::new(move |a| a.number_pages(s, p, f)));
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                    });
                }
                Dialog::About => {
                    self.rex(ui, 72.0);
                    ui.heading("PDF Editor");
                    ui.label(format!("Version {}. A small PDF editor written in Rust.", env!("CARGO_PKG_VERSION")));
                    ui.label("Your files never leave this computer; the program doesn't use the network.");
                    ui.weak("Uses hayro, lopdf and egui. Includes Liberation, Great Vibes, Dancing Script, Sacramento and Caveat fonts (SIL Open Font License).");
                    if ui.button("Close").clicked() || esc {
                        keep = false;
                    }
                }
                Dialog::Password { path, insert, buf, wrong } => {
                    ui.heading("Password needed");
                    ui.label(format!("{} is protected.", path.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string())));
                    let r = ui.add(egui::TextEdit::singleline(buf).password(true).desired_width(f32::INFINITY));
                    if self.working.is_none() && !r.has_focus() && !enter {
                        r.request_focus();
                    }
                    if *wrong {
                        ui.colored_label(ui.visuals().error_fg_color, "That password didn't work.");
                    }
                    ui.horizontal(|ui| {
                        if (ui.button("Open").clicked() || enter) && self.working.is_none() {
                            let (p, i, b) = (path.clone(), *insert, buf.clone());
                            then = Some(Box::new(move |a| a.load(p, i, Some(b))));
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                    });
                }
                Dialog::Unsaved(_) => {
                    ui.heading("Save your changes?");
                    ui.label("This PDF has changes that haven't been saved.");
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked() || enter {
                            keep = false;
                            then = Some(Box::new(|a| a.save(false)));
                        }
                        if ui.button("Don't save").clicked() {
                            keep = false;
                            then = Some(Box::new(|a| {
                                if let Some(x) = a.after_save.take() {
                                    a.go(x);
                                }
                            }));
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                            then = Some(Box::new(|a| a.after_save = None));
                        }
                    });
                }
                Dialog::Sign { strokes, drawing } => {
                    ui.heading("Add your signature");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.signed.2, true, "Type");
                        ui.selectable_value(&mut self.signed.2, false, "Draw");
                    });
                    let mut c = self.color(Tool::Sign);
                    if self.signed.2 {
                        let r = ui.add(egui::TextEdit::singleline(&mut self.signed.0).hint_text("Type your name").char_limit(60).desired_width(f32::INFINITY));
                        if ui.memory(|m| m.focused().is_none()) {
                            r.request_focus();
                        }
                        let shown = if self.signed.0.trim().is_empty() { "Your name" } else { self.signed.0.trim() };
                        for (i, (key, k, _)) in paint::SIGNATURES.iter().enumerate() {
                            let (r, resp) = ui.allocate_exact_size(vec2(460.0, 58.0), Sense::click());
                            let on = self.signed.1 == i;
                            let edge = if on { Stroke::new(2.5, ACCENT) } else { Stroke::new(1.0, Color32::from_gray(190)) };
                            ui.painter().rect(r, 4.0, Color32::WHITE, edge, StrokeKind::Inside);
                            let font = |s: f32| FontId::new(s, egui::FontFamily::Name((*key).into()));
                            let mut g = ui.painter().layout_no_wrap(shown.into(), font(34.0 * k), c32(c));
                            if g.size().x > 430.0 {
                                g = ui.painter().layout_no_wrap(shown.into(), font(34.0 * k * 430.0 / g.size().x), c32(c));
                            }
                            ui.painter_at(r).galley(r.center() - g.size() / 2.0, g, c32(c));
                            if resp.clicked() {
                                self.signed.1 = i;
                            }
                        }
                        let bad = paint::missing(self.signed.1, &self.signed.0);
                        if bad {
                            ui.colored_label(ui.visuals().error_fg_color, "This style can't write some of these letters. Use Draw instead.");
                        }
                        ui.horizontal(|ui| {
                            let ok = !bad && !self.signed.0.trim().is_empty();
                            if ui.add_enabled(ok, egui::Button::new("Place on page")).clicked() || (enter && ok) {
                                keep = false;
                                then = Some(Box::new(|a| a.place_typed_signature()));
                            }
                            if ui.button("Cancel").clicked() || esc {
                                keep = false;
                            }
                            ui.separator();
                            if swatches(ui, &mut c, false) {
                                self.colors.insert(Tool::Sign, c);
                            }
                        });
                        return;
                    }
                    let (r, resp) = ui.allocate_exact_size(vec2(460.0, 170.0), Sense::drag());
                    let p = ui.painter_at(r);
                    p.rect_filled(r, 4.0, Color32::WHITE);
                    p.hline(r.x_range().shrink(24.0), r.max.y - 42.0, Stroke::new(1.0, Color32::from_gray(200)));
                    if let Some(q) = resp.interact_pointer_pos().filter(|_| resp.is_pointer_button_down_on()) {
                        let v = [q.x - r.min.x, q.y - r.min.y];
                        if !*drawing {
                            strokes.push(vec![]);
                            *drawing = true;
                        }
                        let s = strokes.last_mut().unwrap();
                        if s.last().is_none_or(|l| (l[0] - v[0]).hypot(l[1] - v[1]) > 0.7) {
                            s.push(v);
                        }
                    } else {
                        *drawing = false;
                    }
                    for s in strokes.iter() {
                        let v: Vec<Pos2> = s.iter().map(|q| r.min + vec2(q[0], q[1])).collect();
                        if v.len() == 1 {
                            p.circle_filled(v[0], 1.5, c32(c));
                        } else {
                            p.add(Shape::line(v, Stroke::new(2.8, c32(c))));
                        }
                    }
                    ui.horizontal(|ui| {
                        if ui.add_enabled(!strokes.is_empty(), egui::Button::new("Place on page")).clicked() {
                            keep = false;
                            let s = strokes.clone();
                            then = Some(Box::new(move |a| {
                                a.signature = s;
                                a.place_signature();
                            }));
                        }
                        if ui.button("Clear").clicked() {
                            strokes.clear();
                        }
                        if ui.button("Cancel").clicked() || esc {
                            keep = false;
                        }
                        ui.separator();
                        if swatches(ui, &mut c, false) {
                            self.colors.insert(Tool::Sign, c);
                        }
                    });
                    ui.weak("Or use Image to place a scan of your signature. Signatures are kept only until you close the program.");
                }
            }
        });
        if let Dialog::Unsaved(a) = d {
            if keep {
                self.dialog = Some(Dialog::Unsaved(a));
            } else {
                self.after_save = Some(a);
            }
        } else if keep {
            self.dialog = Some(d);
        }
        if let Some(f) = then {
            f(self);
        }
    }

    /// The T. rex, `side` points across.
    fn rex(&mut self, ui: &mut egui::Ui, side: f32) {
        if self.rex.is_none() {
            let Ok(i) = image::load_from_memory(include_bytes!("../assets/icon.png")) else { return };
            let i = i.to_rgba8();
            let size = [i.width() as usize, i.height() as usize];
            let img = egui::ColorImage::from_rgba_unmultiplied(size, i.as_raw());
            let opt = egui::TextureOptions::LINEAR.with_mipmap_mode(Some(egui::TextureFilter::Linear));
            self.rex = Some(ui.ctx().load_texture("rex", img, opt));
        }
        if let Some(t) = &self.rex {
            ui.image((t.id(), vec2(side, side)));
        }
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        let r = ui.available_rect_before_wrap();
        ui.scope_builder(egui::UiBuilder::new().max_rect(Rect::from_center_size(r.center(), vec2(420.0, if self.recent.is_empty() { 340.0 } else { 580.0 }))), |ui| {
            ui.vertical_centered(|ui| {
                self.rex(ui, 120.0);
                ui.add_space(18.0);
                ui.label(RichText::new("Open a PDF to start editing").size(22.0));
                ui.add_space(12.0);
                let b = egui::Button::new(RichText::new("Open PDF").size(15.0).color(Color32::WHITE)).fill(ACCENT).min_size(vec2(130.0, 36.0));
                if ui.add_enabled(self.working.is_none(), b).clicked() {
                    self.guard(After::OpenDialog);
                }
                ui.add_space(8.0);
                ui.weak("or drop a file anywhere in this window");
                if !self.recent.is_empty() {
                    ui.add_space(26.0);
                    ui.label(RichText::new("Recent").strong());
                    for p in self.recent.clone().into_iter().take(6) {
                        let name = p.file_name().map_or(String::new(), |n| n.to_string_lossy().to_string());
                        let b = egui::Button::new(name).truncate().frame(false);
                        if ui.add_enabled(self.working.is_none(), b).on_hover_text(p.display().to_string()).clicked() {
                            self.open_recent(p);
                        }
                    }
                }
            });
        });
    }
}

fn r_x(ui: &egui::Ui) -> egui::Rangef {
    ui.clip_rect().x_range().shrink(6.0)
}

fn seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let d = b - a;
    let t = if d.length_sq() > 0.0 { ((p - a).dot(d) / d.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
    dist_to_rect(p, Rect::from_min_max(a + d * t, a + d * t))
}

fn swatches(ui: &mut egui::Ui, c: &mut [u8; 3], pale: bool) -> bool {
    let set: [[u8; 3]; 6] = if pale {
        [[255, 224, 60], [150, 235, 130], [130, 215, 255], [255, 170, 205], [255, 185, 95], [205, 175, 255]]
    } else {
        [[20, 20, 20], [205, 40, 40], [25, 60, 170], [20, 125, 60], [225, 130, 20], [255, 255, 255]]
    };
    let was = *c;
    for s in set {
        let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
        let on = *c == s;
        ui.painter().circle(r.center(), 8.0, c32(s), Stroke::new(1.0, Color32::from_gray(130)));
        if on {
            ui.painter().circle_stroke(r.center(), 10.5, Stroke::new(2.0, ACCENT));
        }
        if resp.clicked() {
            *c = s;
        }
    }
    ui.color_edit_button_srgb(c).on_hover_text("Other color");
    *c != was
}

/// Write next to the target first, so a crash or full disk can't destroy the original.
fn write_file(path: &Path, b: &[u8]) -> Result<(), String> {
    let name = path.file_name().map_or("out.pdf".into(), |n| n.to_string_lossy().to_string());
    // `create_new` refuses to follow or overwrite anything already there, so nobody sharing
    // the folder can plant a link that redirects the save.
    let salt = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp = path.with_file_name(format!(".{name}.{}-{salt:x}.saving", std::process::id()));
    let done = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).and_then(|mut f| {
        use std::io::Write;
        f.write_all(b)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    });
    done.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{name} couldn't be saved. If it's open in another program, close it there, or use Save as with a different name.\n\n{e}")
    })
}

impl eframe::App for App {
    /// Take plain wheel movement over the pages for ourselves; everything else (the page
    /// list, menus, Ctrl+wheel zoom, sideways scrolling) is left to the toolkit.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.doc.is_none() || self.dialog.is_some() || self.preview.is_some() {
            return;
        }
        let canvas: Option<Rect> = ctx.data(|d| d.get_temp(egui::Id::unique("canvas")));
        let moved = raw.events.iter().rev().find_map(|e| if let egui::Event::PointerMoved(p) = e { Some(*p) } else { None });
        let Some(q) = moved.or_else(|| ctx.pointer_latest_pos()) else { return };
        let popup = ctx.layer_id_at(q).is_some_and(|l| l.order > egui::Order::Middle);
        if popup || !canvas.is_some_and(|c| c.contains(q)) {
            return;
        }
        let speed = ctx.options(|o| o.input_options.line_scroll_speed);
        let (mut by, mut fine) = (0.0, false);
        raw.events.retain(|e| match e {
            egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta, modifiers, .. } if modifiers.is_none() && delta.x == 0.0 => {
                by -= delta.y * speed;
                // Touchpads report fractions of a click, already smooth; only take the edge off.
                fine |= delta.y.fract().abs() > 0.01;
                false
            }
            _ => true,
        });
        if by != 0.0 {
            self.slide(by, if fine { 0.05 } else { 0.22 });
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.frame += 1;
        self.receive();
        for (key, img) in self.render.finished() {
            match img {
                Some(img) => {
                    let opt = egui::TextureOptions::LINEAR;
                    let tex = ctx.load_texture("page", img, opt);
                    self.tex.insert((key.uid, key.thumb), Tex { key, tex, seen: self.frame });
                }
                None => {
                    self.failed.insert(key);
                }
            }
        }
        for f in ctx.input(|i| i.raw.dropped_files.clone()) {
            let p = f.path().to_path_buf();
            let ext = p.extension().map_or(String::new(), |e| e.to_string_lossy().to_lowercase());
            match ext.as_str() {
                "png" | "jpg" | "jpeg" if self.doc.is_some() => {
                    self.commit();
                    self.image_from(&p);
                }
                "pdf" => self.guard(After::Open(p)),
                _ => self.say("Only PDF, PNG and JPEG files can be dropped here."),
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            self.commit();
            if self.doc.as_ref().is_some_and(|d| d.dirty) {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.dialog = Some(Dialog::Unsaved(After::Quit));
            }
        }
        self.shortcuts(&ctx);
        self.search();

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(3.0);
            self.top_bar(ui);
            if self.doc.is_some() {
                ui.separator();
                self.tool_bar(ui);
                if self.find.open {
                    ui.separator();
                    self.find_bar(ui);
                }
            }
            ui.add_space(3.0);
        });
        let mut jobs = Vec::new();
        let mut thumbs = Vec::new();
        if self.doc.is_some() {
            egui::Panel::left("pages").default_size(170.0).size_range(110.0..=280.0).show(ui, |ui| {
                self.sidebar(ui, &mut thumbs);
            });
        }
        let bg = if ctx.global_style().visuals.dark_mode { Color32::from_gray(38) } else { Color32::from_rgb(214, 217, 219) };
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(bg)).show(ui, |ui| {
            let r = ui.available_rect_before_wrap();
            ui.data_mut(|d| d.insert_temp(egui::Id::unique("canvas"), r));
            if self.doc.is_some() {
                self.canvas(ui, &mut jobs);
            } else {
                self.welcome(ui);
            }
        });
        let mut first = Vec::new();
        self.print_window(&ctx, &mut first);
        first.extend(jobs);
        first.extend(thumbs);
        self.render.want(first);
        // Drop pictures of pages that haven't been on screen for a while, by the memory they
        // take: deeply zoomed pages are many times bigger than others.
        for (thumb, max) in [(false, 128 << 20), (true, 32 << 20)] {
            let size = |t: &Tex| t.tex.resolution()[0] * t.tex.resolution()[1] * 4;
            let mut total: usize = self.tex.iter().filter(|(k, _)| k.1 == thumb).map(|(_, t)| size(t)).sum();
            if total > max {
                let mut v: Vec<(u64, u64, usize)> = self.tex.iter().filter(|(k, _)| k.1 == thumb).map(|(k, t)| (t.seen, k.0, size(t))).collect();
                v.sort();
                for (seen, uid, size) in v {
                    if total <= max || seen + 2 >= self.frame {
                        break;
                    }
                    self.tex.remove(&(uid, thumb));
                    total -= size;
                }
            }
        }
        self.dialogs(&ctx);

        if let Some((s, t0)) = self.toast.clone() {
            let age = ctx.input(|i| i.time) - t0;
            let life = 3.0 + s.len() as f64 * 0.04;
            if age > life {
                self.toast = None;
            } else {
                egui::Area::new(egui::Id::unique("toast")).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -26.0)).order(egui::Order::Foreground).interactable(false).show(&ctx, |ui| {
                    egui::Frame::NONE.fill(Color32::from_gray(35)).corner_radius(6).inner_margin(egui::Margin::symmetric(14, 9)).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(s).color(Color32::WHITE)).extend());
                    });
                });
                ctx.request_repaint_after(std::time::Duration::from_millis(((life - age) * 1000.0) as u64 + 20));
            }
        }
        let title = match &self.doc {
            Some(d) => {
                let n = d.path.as_ref().and_then(|p| p.file_name()).map_or(d.base.name.clone(), |n| n.to_string_lossy().to_string());
                format!("{}{n} - PDF Editor", if d.dirty { "• " } else { "" })
            }
            None => "PDF Editor".into(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }
}
