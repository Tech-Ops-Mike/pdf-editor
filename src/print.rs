//! Printing. Pages are drawn at the printer's own resolution and sent as pictures, so the
//! paper shows exactly what the window shows.
use std::sync::Arc;

use pdf_editor::convert;
use pdf_editor::engine::{self, Picture8, Source};
use pdf_editor::model::PageState;

/// What the printer can put on a sheet, in its own dots.
#[derive(Clone, Copy, Debug)]
pub struct Sheet {
    pub dpi: [f64; 2],
    pub paper: [i32; 2],
    /// Top-left of the area the printer can reach, and that area's size.
    pub offset: [i32; 2],
    pub area: [i32; 2],
}

/// How page size relates to paper size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fit {
    /// Real size, made smaller only if it wouldn't fit.
    Shrink,
    /// As large as the paper allows.
    Fill,
    /// Real size no matter what; may be cut off.
    Actual,
}

/// One- or two-sided, by the edge the sheet turns on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sides {
    One,
    Long,
    Short,
}

/// Everything about a job besides the printer and the pages.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Options {
    pub copies: u32,
    pub fit: Fit,
    pub sides: Sides,
    /// Pages per side of paper: 1, 2 or 4.
    pub up: usize,
    pub gray: bool,
}

/// What a printer says about itself.
pub struct Printer {
    pub sheet: Sheet,
    pub setup: Setup,
    pub can_duplex: bool,
    pub sides: Sides,
}

/// Lay out one side of a sheet. Says whether it reads sideways on the paper, and where each
/// page goes, measured from the printable corner.
pub fn side(sizes: &[(f64, f64)], s: Sheet, mode: Fit, up: usize) -> (bool, Vec<Placed>) {
    let Some(first) = sizes.first() else { return (false, vec![]) };
    if up < 2 {
        let p = place(*first, s, mode);
        return (p.turn, vec![p]);
    }
    let tall = s.paper[1] as f64 / s.dpi[1] >= s.paper[0] as f64 / s.dpi[0];
    let (cols, rows) = match (up, tall) {
        (2, true) => (1, 2),
        (2, false) => (2, 1),
        _ => (2, 2),
    };
    // A tenth of an inch between pages.
    let gap = [(s.dpi[0] / 10.0) as i32, (s.dpi[1] / 10.0) as i32];
    let cell = [(s.area[0] - gap[0] * (cols - 1)) / cols, (s.area[1] - gap[1] * (rows - 1)) / rows];
    let part = Sheet { dpi: s.dpi, paper: cell, offset: [0, 0], area: cell };
    // Real size makes no sense for several pages at once unless they fit.
    let mode = if mode == Fit::Actual { Fit::Shrink } else { mode };
    let turn = place(*first, part, mode).turn;
    let across = if turn { rows } else { cols };
    let out = sizes
        .iter()
        .enumerate()
        .map(|(i, size)| {
            // Reading order as the side is held, then where that is on the paper.
            let (c, r) = (i as i32 % across, i as i32 / across);
            let (c, r) = if turn { (r, across - 1 - c) } else { (c, r) };
            let mut p = place(*size, part, mode);
            p.x += c * (cell[0] + gap[0]);
            p.y += r * (cell[1] + gap[1]);
            p
        })
        .collect();
    (turn, out)
}

/// Whether the back of a sheet appears beside the front (turned like a book) rather than
/// below it (turned like a notepad), when the front is held upright.
pub fn beside(s: Sheet, sides: Sides, front_turned: bool) -> bool {
    let tall = s.paper[1] as f64 / s.dpi[1] >= s.paper[0] as f64 / s.dpi[0];
    (tall == (sides == Sides::Long)) != front_turned
}

/// A printer's own settings (paper, tray, color...), as its driver stores them.
pub type Setup = Vec<u64>;

/// Page numbers such as "1-3, 5", counted from zero.
pub fn parse_range(s: &str, count: usize) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once(['-', '–']) {
            Some((a, b)) => (a.trim().parse::<usize>().ok()?, b.trim().parse::<usize>().ok()?),
            None => (part.parse().ok()?, part.parse().ok()?),
        };
        if a < 1 || b < a || b > count {
            return None;
        }
        out.extend(a - 1..b);
    }
    (!out.is_empty()).then_some(out)
}

/// Where a page lands on the sheet.
#[derive(Debug, PartialEq)]
pub struct Placed {
    /// Turned a quarter to suit the paper.
    pub turn: bool,
    /// Pixels to draw per point.
    pub scale: f64,
    /// Printed size relative to the page's real size.
    pub fit: f64,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Above this, dots are doubled up: finer pictures only make the job slower to send.
const MAX_DPI: f64 = 300.0;

/// Centered on the paper, turned to suit it.
pub fn place(size: (f64, f64), s: Sheet, mode: Fit) -> Placed {
    let (pw, ph) = size;
    let paper = [s.paper[0] as f64 / s.dpi[0], s.paper[1] as f64 / s.dpi[1]];
    let turn = (pw - ph) * (paper[0] - paper[1]) < 0.0;
    let (w, h) = if turn { (ph, pw) } else { (pw, ph) };
    let dots = [w / 72.0 * s.dpi[0], h / 72.0 * s.dpi[1]];
    let most = (s.area[0] as f64 / dots[0]).min(s.area[1] as f64 / dots[1]);
    let fit = match mode {
        Fit::Shrink => most.min(1.0),
        Fit::Fill => most,
        Fit::Actual => 1.0,
    };
    let (w, h) = ((dots[0] * fit).round() as i32, (dots[1] * fit).round() as i32);
    let at = |i: usize, d: i32| {
        let middle = (s.paper[i] - d) / 2 - s.offset[i];
        if mode == Fit::Actual { middle } else { middle.clamp(0, (s.area[i] - d).max(0)) }
    };
    let step = (s.dpi[0] / MAX_DPI).ceil().max(1.0);
    Placed { turn, fit, scale: s.dpi[0] / 72.0 * fit / step, x: at(0, w), y: at(1, h), w: w.max(1), h: h.max(1) }
}

/// Take the color out of RGBA pixels, keeping their apparent brightness.
pub fn to_gray(px: &mut [u8]) {
    for c in px.chunks_exact_mut(4) {
        let v = ((c[0] as u32 * 77 + c[1] as u32 * 150 + c[2] as u32 * 29) >> 8) as u8;
        (c[0], c[1], c[2]) = (v, v, v);
    }
}

/// A page ready to send: bottom row first, blue-green-red, rows padded to four bytes.
pub fn dots(src: &Arc<Source>, idx: usize, p: &Placed, gray: bool) -> Result<(usize, usize, Vec<u8>), String> {
    let mut im: Picture8 = convert::draw(src, idx, p.scale as f32)?;
    if gray {
        to_gray(&mut im.2);
    }
    let (w, h) = if p.turn { (im.1, im.0) } else { (im.0, im.1) };
    let row = (w * 3).div_ceil(4) * 4;
    let mut out = vec![255u8; row * h];
    for y in 0..h {
        for x in 0..w {
            // A quarter turn counterclockwise, the usual way for landscape pages.
            let (sx, sy) = if p.turn { (im.0 - 1 - y, x) } else { (x, y) };
            let i = (sy * im.0 + sx) * 4;
            let o = (h - 1 - y) * row + x * 3;
            (out[o], out[o + 1], out[o + 2]) = (im.2[i + 2], im.2[i + 1], im.2[i]);
        }
    }
    Ok((w, h, out))
}

#[cfg(windows)]
pub use win::{printers, run, settings, sheet};

/// Stand-ins so the window can be developed on other systems.
#[cfg(not(windows))]
mod other {
    use super::*;
    pub fn printers() -> (Vec<String>, Option<String>) {
        (vec!["Office printer".into(), "Label printer".into()], Some("Office printer".into()))
    }
    pub fn sheet(name: &str, _: &Setup) -> Result<Printer, String> {
        let label = name.starts_with("Label");
        let sheet = if label {
            Sheet { dpi: [203.0; 2], paper: [812, 1218], offset: [0, 0], area: [812, 1218] }
        } else {
            Sheet { dpi: [600.0; 2], paper: [5100, 6600], offset: [100, 100], area: [4900, 6400] }
        };
        Ok(Printer { sheet, setup: vec![], can_duplex: !label, sides: Sides::One })
    }
    pub fn settings(_: &str, _: &Setup) -> Option<(Setup, u32)> {
        None
    }
    pub fn run(_: &str, _: &Setup, _: Options, _: &str, pages: &[PageState]) -> Result<bool, String> {
        let _ = (dots, engine::settled(pages, false)?);
        Err("Printing is only available on Windows.".into())
    }
}
#[cfg(not(windows))]
pub use other::{printers, run, settings, sheet};

#[cfg(windows)]
mod win {
    use std::ptr::{null, null_mut};

    use super::*;
    use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_PRINT_CANCELLED, GetLastError};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::Graphics::Printing::*;
    use windows_sys::Win32::Storage::Xps::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().filter(|c| *c != 0).chain([0]).collect()
    }

    /// Text of a zero-terminated string.
    ///
    /// # Safety
    /// `p` must be null or point to a zero-terminated string.
    unsafe fn text(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        // SAFETY: the caller promises a terminator before the end of the allocation.
        unsafe {
            let n = (0..).take_while(|i| *p.add(*i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        }
    }

    /// Installed printers and the default one.
    pub fn printers() -> (Vec<String>, Option<String>) {
        let mut names = Vec::new();
        let (mut need, mut count) = (0u32, 0u32);
        let kinds = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        // SAFETY: the first call only asks how much room is needed. The second gets a buffer of
        // that size, aligned for the structures; their strings point into the same buffer.
        unsafe {
            EnumPrintersW(kinds, null(), 4, null_mut(), 0, &mut need, &mut count);
            let mut buf = vec![0u64; (need as usize).div_ceil(8) + 1];
            let room = (buf.len() * 8) as u32;
            if need > 0 && EnumPrintersW(kinds, null(), 4, buf.as_mut_ptr().cast(), room, &mut need, &mut count) != 0 {
                for p in std::slice::from_raw_parts(buf.as_ptr().cast::<PRINTER_INFO_4W>(), count as usize) {
                    names.push(text(p.pPrinterName));
                }
            }
        }
        names.retain(|n| !n.is_empty());
        names.sort_by_key(|n| n.to_lowercase());
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        // SAFETY: `n` is the buffer's length.
        let ok = unsafe { GetDefaultPrinterW(buf.as_mut_ptr(), &mut n) } != 0;
        // SAFETY: on success the buffer holds a terminated string.
        let default = ok.then(|| unsafe { text(buf.as_ptr()) });
        (names, default)
    }

    /// Ask the driver for its settings, starting from `setup`; with `prompt` it shows its own window.
    fn driver(name: &str, setup: &Setup, prompt: bool) -> Option<Setup> {
        let wname = wide(name);
        let mut h = PRINTER_HANDLE::default();
        // SAFETY: `wname` is terminated and outlives every use; the printer is closed once below.
        // The driver says how large its settings are and gets a zeroed buffer of that size.
        unsafe {
            if OpenPrinterW(wname.as_ptr(), &mut h, null()) == 0 {
                return None;
            }
            let owner = if prompt { GetActiveWindow() } else { null_mut() };
            let size = DocumentPropertiesW(null_mut(), h, wname.as_ptr(), null_mut(), null(), 0);
            let mut out = None;
            if size > 0 {
                let mut buf: Setup = vec![0; (size as usize).max(size_of::<DEVMODEW>()).div_ceil(8) + 1];
                let have = !setup.is_empty();
                let mode = DM_OUT_BUFFER | if have { DM_IN_BUFFER } else { 0 } | if prompt { DM_IN_PROMPT } else { 0 };
                let from = if have { setup.as_ptr().cast() } else { null() };
                // 1 is IDOK; the window returns 2 when cancelled.
                if DocumentPropertiesW(owner, h, wname.as_ptr(), buf.as_mut_ptr().cast(), from, mode) == 1 {
                    out = Some(buf);
                }
            }
            ClosePrinter(h);
            out
        }
    }

    /// Copies are made by this program, so take the count out of the driver's settings.
    fn take_copies(setup: &mut Setup) -> u32 {
        if setup.len() * 8 < size_of::<DEVMODEW>() {
            return 1;
        }
        // SAFETY: the buffer is aligned, large enough, and was filled in by the driver.
        let m = unsafe { &mut *setup.as_mut_ptr().cast::<DEVMODEW>() };
        if m.dmFields & DM_COPIES == 0 {
            return 1;
        }
        // SAFETY: printers use this member of the union.
        let c = unsafe { &mut m.Anonymous1.Anonymous1.dmCopies };
        std::mem::replace(c, 1).max(1) as u32
    }

    fn devmode(setup: &mut Setup) -> Option<&mut DEVMODEW> {
        // SAFETY: the buffer is aligned, large enough, and was filled in by the driver.
        (setup.len() * 8 >= size_of::<DEVMODEW>()).then(|| unsafe { &mut *setup.as_mut_ptr().cast::<DEVMODEW>() })
    }

    fn sides_of(setup: &mut Setup) -> Sides {
        match devmode(setup) {
            Some(m) if m.dmFields & DM_DUPLEX != 0 && m.dmDuplex == DMDUP_VERTICAL => Sides::Long,
            Some(m) if m.dmFields & DM_DUPLEX != 0 && m.dmDuplex == DMDUP_HORIZONTAL => Sides::Short,
            _ => Sides::One,
        }
    }

    /// Put our choices into the driver's settings and let the driver check them over.
    fn with_options(name: &str, setup: &Setup, o: Options, can_duplex: bool) -> Setup {
        let mut s = setup.clone();
        if let Some(m) = devmode(&mut s) {
            if can_duplex {
                m.dmFields |= DM_DUPLEX;
                m.dmDuplex = match o.sides {
                    Sides::One => DMDUP_SIMPLEX,
                    Sides::Long => DMDUP_VERTICAL,
                    Sides::Short => DMDUP_HORIZONTAL,
                };
            }
            if o.gray {
                m.dmFields |= DM_COLOR;
                m.dmColor = DMCOLOR_MONOCHROME;
            }
        }
        driver(name, &s, false).unwrap_or(s)
    }

    fn can_duplex(name: &str) -> bool {
        let n = wide(name);
        // SAFETY: a query that writes nothing; the string outlives the call.
        unsafe { DeviceCapabilitiesW(n.as_ptr(), null(), DC_DUPLEX, null_mut(), null()) == 1 }
    }

    fn mode(setup: &Setup) -> *const DEVMODEW {
        if setup.is_empty() { null() } else { setup.as_ptr().cast() }
    }

    fn caps(dc: HDC) -> Sheet {
        // SAFETY: plain queries on a valid handle.
        let cap = |i: u32| unsafe { GetDeviceCaps(dc, i as i32) };
        Sheet {
            dpi: [cap(LOGPIXELSX).max(1) as f64, cap(LOGPIXELSY).max(1) as f64],
            paper: [cap(PHYSICALWIDTH).max(cap(HORZRES)), cap(PHYSICALHEIGHT).max(cap(VERTRES))],
            offset: [cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY)],
            area: [cap(HORZRES), cap(VERTRES)],
        }
    }

    /// Paper and margins of a printer with the given settings, or its usual ones.
    pub fn sheet(name: &str, setup: &Setup) -> Result<Printer, String> {
        let mut setup = if setup.is_empty() { driver(name, setup, false).unwrap_or_default() } else { setup.clone() };
        take_copies(&mut setup);
        let wname = wide(name);
        // SAFETY: the strings and settings outlive the call; the handle is released once.
        let s = unsafe {
            let dc = CreateICW(wide("WINSPOOL").as_ptr(), wname.as_ptr(), null(), mode(&setup));
            if dc.is_null() {
                return Err("This printer isn't responding. Check that it's on and connected.".into());
            }
            let s = caps(dc);
            DeleteDC(dc);
            s
        };
        if s.area[0] < 1 || s.area[1] < 1 {
            return Err("This printer didn't report a paper size.".into());
        }
        let sides = sides_of(&mut setup);
        Ok(Printer { sheet: s, can_duplex: can_duplex(name), sides, setup })
    }

    /// Show the printer's own settings window. Returns the new settings and number of copies.
    pub fn settings(name: &str, setup: &Setup) -> Option<(Setup, u32)> {
        let mut s = driver(name, setup, true)?;
        let n = take_copies(&mut s);
        Some((s, n))
    }

    struct Dc(HDC);
    impl Drop for Dc {
        fn drop(&mut self) {
            // SAFETY: created by `run` and released once.
            unsafe { DeleteDC(self.0) };
        }
    }

    /// Send the pages. False if the person cancelled, such as in "Print to PDF".
    pub fn run(name: &str, setup: &Setup, o: Options, title: &str, pages: &[PageState]) -> Result<bool, String> {
        // Edits, form entries and redactions are applied first, as when saving.
        let src = engine::settled(pages, false)?;
        let setup = with_options(name, setup, o, can_duplex(name));
        let wname = wide(name);
        // SAFETY: the strings and settings outlive the call.
        let dc = Dc(unsafe { CreateDCW(wide("WINSPOOL").as_ptr(), wname.as_ptr(), null(), mode(&setup)) });
        if dc.0.is_null() {
            return Err("The printer isn't responding. Check that it's on and connected.".into());
        }
        let sheet = caps(dc.0);
        let doc = wide(title);
        let info = DOCINFOW { cbSize: size_of::<DOCINFOW>() as i32, lpszDocName: doc.as_ptr(), ..Default::default() };
        // SAFETY: `info` and `doc` outlive the call.
        if unsafe { StartDocW(dc.0, &info) } <= 0 {
            // SAFETY: plain query.
            return match unsafe { GetLastError() } {
                ERROR_CANCELLED | ERROR_PRINT_CANCELLED => Ok(false),
                e => Err(format!("The printer didn't accept the document (error {e}).")),
            };
        }
        let abort = |e: String| {
            // SAFETY: a document was started above.
            unsafe { AbortDoc(dc.0) };
            Err(e)
        };
        let sides: Vec<Vec<usize>> = (0..src.pages.len()).collect::<Vec<_>>().chunks(o.up.max(1)).map(|c| c.to_vec()).collect();
        for copy in 0..o.copies.max(1) {
            // Each copy starts on a fresh sheet, not on the back of the one before.
            if copy > 0 && o.sides != Sides::One && sides.len() % 2 == 1 && !blank(dc.0) {
                return abort("The printer stopped responding, so printing was cancelled.".into());
            }
            for pages in &sides {
                let sizes: Vec<_> = pages.iter().map(|i| pdf_editor::model::view_size(src.pages[*i].crop, src.pages[*i].rot)).collect();
                let (_, spots) = side(&sizes, sheet, o.fit, o.up);
                // SAFETY: a document is open.
                let mut ok = unsafe { StartPage(dc.0) } > 0;
                for (i, at) in pages.iter().zip(&spots) {
                    if !ok {
                        break;
                    }
                    match dots(&src, *i, at, o.gray) {
                        Ok((w, h, data)) => ok = send(dc.0, at, w, h, &data),
                        Err(e) => return abort(e),
                    }
                }
                // SAFETY: the page was started above.
                if !ok || unsafe { EndPage(dc.0) } <= 0 {
                    return abort("The printer stopped responding, so printing was cancelled.".into());
                }
            }
        }
        // SAFETY: a document was started above.
        if unsafe { EndDoc(dc.0) } <= 0 {
            return Err("The printer didn't finish the document.".into());
        }
        Ok(true)
    }

    fn blank(dc: HDC) -> bool {
        // SAFETY: a document is open.
        unsafe { StartPage(dc) > 0 && EndPage(dc) > 0 }
    }

    /// Paint one page onto the side that is open.
    fn send(dc: HDC, at: &Placed, w: usize, h: usize, data: &[u8]) -> bool {
        let row = (w * 3).div_ceil(4) * 4;
        // In strips: many printer drivers can't take a whole page at once.
        const STRIP: usize = 256;
        let y_at = |y: usize| at.y + (y as i64 * at.h as i64 / h as i64) as i32;
        let mut ok = true;
        for y in (0..h).step_by(STRIP) {
            let end = (y + STRIP).min(h);
            let bits = &data[(h - end) * row..(h - y) * row];
            if bits.iter().all(|b| *b == 255) {
                continue; // nothing but paper
            }
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: (end - y) as i32,
                biPlanes: 1,
                biBitCount: 24,
                biCompression: BI_RGB,
                ..Default::default()
            };
            // SAFETY: `bits` holds exactly the rows the header describes.
            let r = unsafe {
                StretchDIBits(
                    dc, at.x, y_at(y), at.w, y_at(end) - y_at(y), 0, 0, w as i32, (end - y) as i32,
                    bits.as_ptr().cast(), &bi, DIB_RGB_COLORS, SRCCOPY,
                )
            };
            ok &= r != 0 && r != GDI_ERROR;
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LETTER: Sheet = Sheet { dpi: [600.0; 2], paper: [5100, 6600], offset: [100, 100], area: [4900, 6400] };

    #[test]
    fn places_pages() {
        // Letter on Letter: shrunk just enough to clear the margins, centered.
        let p = place((612.0, 792.0), LETTER, Fit::Shrink);
        assert!(!p.turn && p.w <= 4900 && p.h <= 6400 && p.w > 4850);
        assert!((p.x + p.w / 2 + 100 - 2550).abs() <= 1 && (p.y + p.h / 2 + 100 - 3300).abs() <= 1);
        // Drawn at 300 and doubled.
        assert!((p.scale * 612.0 * 2.0 - p.w as f64).abs() < 2.0);
        // Small pages keep their real size.
        let p = place((288.0, 432.0), LETTER, Fit::Shrink);
        assert_eq!((p.w, p.h), (2400, 3600));
        assert_eq!(place((288.0, 432.0), LETTER, Fit::Fill).h, 6400);
        let p = place((612.0, 792.0), LETTER, Fit::Actual);
        assert_eq!((p.x, p.y, p.w, p.h), (-100, -100, 5100, 6600));
        // Landscape turns.
        assert!(place((792.0, 612.0), LETTER, Fit::Shrink).turn);
        // A 4 × 6 inch label on a 203 dpi label printer: dot for dot.
        let label = Sheet { dpi: [203.0; 2], paper: [812, 1218], offset: [0, 0], area: [812, 1218] };
        let p = place((288.0, 432.0), label, Fit::Shrink);
        assert_eq!((p.x, p.y, p.w, p.h, p.turn), (0, 0, 812, 1218, false));
        assert!((p.scale * 72.0 - 203.0).abs() < 1e-9);
    }

    #[test]
    fn lays_out_several_pages() {
        // Two portrait pages lie side by side on paper held sideways: the first ends up
        // toward the bottom of the upright sheet.
        let p = (612.0, 792.0);
        let (turn, v) = side(&[p, p], LETTER, Fit::Shrink, 2);
        assert!(turn && v[0].turn && v[0].y > v[1].y && v[0].h <= 3200);
        // Two landscape pages stack, first on top.
        let l = (792.0, 612.0);
        let (turn, v) = side(&[l, l], LETTER, Fit::Shrink, 2);
        assert!(!turn && v[0].y < v[1].y);
        // Four: left to right, then down.
        let (turn, v) = side(&[p; 4], LETTER, Fit::Shrink, 4);
        assert!(!turn && v[0].x < v[1].x && v[0].y == v[1].y && v[2].x == v[0].x && v[2].y > v[0].y);
        for q in v {
            assert!(q.x >= 0 && q.y >= 0 && q.x + q.w <= 4900 && q.y + q.h <= 6400);
        }
        // Book for long edge, notepad for short edge; the other way round when sideways.
        assert!(beside(LETTER, Sides::Long, false) && !beside(LETTER, Sides::Short, false));
        assert!(!beside(LETTER, Sides::Long, true) && beside(LETTER, Sides::Short, true));
    }

    #[test]
    fn reads_page_ranges() {
        assert_eq!(parse_range("1-3, 5", 6), Some(vec![0, 1, 2, 4]));
        assert_eq!(parse_range(" 2 ", 2), Some(vec![1]));
        for bad in ["", "0", "3-1", "7", "a", "1-", "2-9"] {
            assert_eq!(parse_range(bad, 6), None, "{bad}");
        }
    }

    #[test]
    fn turns_pictures_the_right_way() {
        let src = Arc::new(Source::load("a".into(), std::fs::read("tests/a.pdf").unwrap(), None).ok().unwrap());
        let up = dots(&src, 0, &Placed { turn: false, scale: 0.5, fit: 1.0, x: 0, y: 0, w: 1, h: 1 }, false).unwrap();
        let side = dots(&src, 0, &Placed { turn: true, scale: 0.5, fit: 1.0, x: 0, y: 0, w: 1, h: 1 }, false).unwrap();
        assert_eq!((up.0, up.1), (side.1, side.0));
        let px = |d: &(usize, usize, Vec<u8>), x: usize, y: usize| d.2[(d.1 - 1 - y) * (d.0 * 3).div_ceil(4) * 4 + x * 3];
        // The page's top-left corner ends up at the bottom left.
        for (x, y) in [(60, 130), (40, 45), (80, 45), (150, 20)] {
            assert_eq!(px(&up, x, y), px(&side, y, side.1 - 1 - x));
        }
    }
}
