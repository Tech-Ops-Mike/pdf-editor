# PDF Editor

A small PDF editor for 64-bit Windows, written in Rust. One file, nothing to install, no network access.

## Tools

| Tool | Key | What it does |
|---|---|---|
| Select | V | Move, resize or delete things you added; copy text; fill in form fields |
| Edit text | E | Change a line of text already in the PDF, or drag it somewhere else |
| Add text | T | Type anywhere; drag a box by its tab or border to move it |
| Highlight | H | Highlight, underline or strike out text; or highlight a drawn box |
| Draw, Line, Arrow, Box | P, L, A, B | Mark up the page (hold Shift for straight lines) |
| Check, X mark | K, X | Click to stamp a mark; ticks real form check boxes |
| Cover | C | Hides content visually only; it stays in the file |
| Redact | R | Permanently removes content on save; the page becomes an image |
| Image, Sign | I, S | Place a PNG/JPEG or a typed or drawn signature |

Right-click a page thumbnail to rotate, duplicate, delete, extract or insert pages, or to add page numbers. Drag thumbnails to reorder.

Ctrl+O open, Ctrl+S save, Ctrl+P print, Ctrl+Shift+S save as, Ctrl+Z / Ctrl+Y undo and redo, Ctrl+C / Ctrl+X / Ctrl+V copy, cut and paste (text, pictures and added objects), Ctrl+F find, Ctrl+G go to page, Ctrl+wheel zoom, middle button to drag the page. F1 lists them all.

File > Password sets, changes or removes a password (256-bit AES). File > Open recent keeps the last ten file names in `%APPDATA%\PDF Editor`; it can be cleared there. Links ask before opening anything outside the program.

## Exporting

File > Export to saves the document as Word (.docx), plain text, a web page, or PNG/JPEG pictures at 200 dpi. Right-click thumbnails to export only some pages. Word and web export rebuild paragraphs, styles, columns, simple tables (as tabs) and pictures from the page; lines, boxes and drawings are left out, and complex layouts need touching up.

## Printing

Ctrl+P shows each sheet as it will come out, for the chosen printer and paper. Pick all pages, the selected thumbnails, or a range such as `1-3, 5`. Pages print at real size (shrunk if too big), enlarged to fill the paper, or strictly at real size. Unsaved changes are included. Options: both sides (long or short edge) with a preview of front and back, 1, 2 or 4 pages per side, black and white, odd or even pages.

## Limits

- Text is edited a line at a time; paragraphs don't re-wrap.
- New text covers Western European characters only.
- Scanned pages have no editable text (there is no OCR).
- Objects become part of the page when saved. After reopening, added text is still editable with Edit text, but shapes can't be moved.
- Redaction clears page content, form values and hidden metadata. Check the document title, bookmarks and attachments yourself.
- Protected PDFs keep their password and permissions when saved. Saving a digitally signed PDF invalidates the signature.

## Building

Install Rust 1.95 or newer from rustup.rs, then run `cargo build --release`. The program is `target/release/pdf-editor.exe`. Run the tests with `cargo test`.

## Layout

- `src/engine.rs` loads, draws and writes PDFs
- `src/convert.rs` Word, web, text and picture export
- `src/text.rs` finds text and fonts on a page
- `src/model.rs` edit data and coordinates
- `src/app.rs` window, tools and mouse handling
- `src/render.rs`, `src/paint.rs`, `src/icons.rs` background drawing and on-screen objects

Liberation fonts in `assets/` are licensed under the SIL Open Font License 1.1, as are the signature fonts (`sign-*.ttf`).

The installer: `packaging/build-msi.sh path/to/pdf-editor.exe "PDF Editor.msi"` (needs `wixl`).

## Security checks

`cargo audit` looks for known problems in the libraries. `cargo run --release --example fuzz -- tests/*.pdf` feeds damaged copies of PDFs through everything that touches a file and reports crashes and hangs.
