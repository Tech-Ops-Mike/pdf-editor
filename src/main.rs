#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod icons;
mod paint;
mod print;
mod render;

use eframe::egui;

/// Opening a PDF starts the program in that PDF's folder. Don't let Windows pick up program
/// libraries (DLLs) someone left next to the document.
#[cfg(windows)]
fn ignore_dlls_in_document_folder() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetDllDirectoryW(path: *const u16) -> i32;
    }
    // SAFETY: the argument is a valid, empty, zero-terminated string.
    unsafe { SetDllDirectoryW([0u16].as_ptr()) };
}

/// Open a web or mail address in the person's own browser or mail program.
pub fn open_link(url: &str) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};
        let wide = |s: &str| s.encode_utf16().filter(|c| *c != 0).chain([0]).collect::<Vec<u16>>();
        let (verb, url) = (wide("open"), wide(url));
        // SAFETY: both strings are terminated and outlive the call.
        unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), url.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    }
    #[cfg(not(windows))]
    eprintln!("open {url}");
}

fn main() {
    #[cfg(windows)]
    ignore_dlls_in_document_folder();
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    let retry = args.iter().position(|a| a == "--directx").map(|i| args.remove(i)).is_some();
    let file = args.first().map(std::path::PathBuf::from);

    let icon = image::load_from_memory(include_bytes!("../assets/icon.png")).map(|i| i.to_rgba8()).ok();
    let mut vp = egui::ViewportBuilder::default()
        .with_title("PDF Editor")
        .with_inner_size([1280.0, 860.0])
        .with_min_inner_size([760.0, 480.0])
        .with_drag_and_drop(true);
    if let Some(i) = icon {
        vp = vp.with_icon(egui::IconData { width: i.width(), height: i.height(), rgba: i.into_raw() });
    }
    let opts = eframe::NativeOptions {
        viewport: vp,
        // OpenGL starts fastest. Some machines (remote desktops, basic display drivers) lack
        // it, so fall back to DirectX, which Windows can always run in software.
        renderer: if retry { eframe::Renderer::Wgpu } else { eframe::Renderer::Glow },
        ..Default::default()
    };
    let f = file.clone();
    let r = eframe::run_native("PDF Editor", opts, Box::new(move |cc| Ok(Box::new(app::App::new(cc, f)))));
    if let Err(e) = r {
        if !retry && let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).arg("--directx").args(file).spawn();
            return;
        }
        rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("PDF Editor")
            .set_description(format!("PDF Editor couldn't open its window.\n\n{e}"))
            .show();
    }
}
