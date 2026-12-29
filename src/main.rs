#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod config;
mod covers;
mod fade;
mod icons;
mod library;
mod media;
mod merge;
mod player;
mod playlists;
mod queue;
mod sound;
mod ui;

use eframe::egui;

fn main() -> eframe::Result {
    let dir = config::dir();
    let _ = std::fs::create_dir_all(&dir);

    // Only one player at a time: a second launch brings up the first.
    let lock = std::fs::File::create(dir.join("running.lock"));
    if let Ok(file) = &lock
        && matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
    {
        show_running();
        return Ok(());
    }

    let icon_png = include_bytes!("../assets/icon.png");
    let icon_file = dir.join("icon.png");
    let _ = std::fs::write(&icon_file, icon_png);

    let config = config::Config::load();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("SaberTunes")
        .with_app_id("SaberTunes")
        .with_inner_size(config.window.unwrap_or([1220.0, 760.0]))
        .with_min_inner_size([760.0, 560.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(icon_png) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, renderer: eframe::Renderer::Glow, ..Default::default() };
    eframe::run_native(
        "SaberTunes",
        options,
        Box::new(move |cc| {
            remember_window(cc);
            // Before the window is first shown, or it opens with a light title bar.
            if let Some(window) = cc.winit_window() {
                dark_title_bar(window);
            }
            let commands = player::commands();
            let (media, media_error) = match media::Media::new(window_handle(cc), commands.0.clone(), icon_file) {
                Ok(m) => (Some(m), None),
                Err(_) if media::grab_keys(commands.0.clone()) => (None, None),
                Err(e) => (None, Some(format!("Keyboard media keys aren't available: {e}"))),
            };
            let ctx = cc.egui_ctx.clone();
            let (handle, thread) = player::spawn(commands, media, config.volume, config.shuffle, config.repeat, (config.fade, config.fade_secs, config.fade_overlap), move || ctx.request_repaint());
            Ok(Box::new(ui::App::new(cc, config, handle, thread, media_error)))
        }),
    )
}

/// Windows would otherwise colour the title bar by its own light or dark setting.
#[cfg(windows)]
pub fn dark_title_bar(window: &winit::window::Window) {
    window.set_theme(Some(winit::window::Theme::Dark));
}
#[cfg(not(windows))]
pub fn dark_title_bar<T>(_: &T) {}

#[cfg(windows)]
fn window_handle(cc: &eframe::CreationContext<'_>) -> isize {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match cc.window_handle().map(|h| h.as_raw()) {
        Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
        _ => 0,
    }
}
#[cfg(not(windows))]
fn window_handle(_: &eframe::CreationContext<'_>) -> isize {
    0
}

/// Note our window handle so a second launch can find it (the title changes).
fn remember_window(cc: &eframe::CreationContext<'_>) {
    let _ = std::fs::write(config::dir().join("window"), window_handle(cc).to_string());
}

#[cfg(windows)]
fn show_running() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, SW_RESTORE, SetForegroundWindow, ShowWindow};
    let Ok(text) = std::fs::read_to_string(config::dir().join("window")) else { return };
    let Ok(hwnd) = text.trim().parse::<isize>() else { return };
    let hwnd = hwnd as *mut core::ffi::c_void;
    // SAFETY: plain window calls; an invalid handle just makes them fail.
    unsafe {
        if IsWindow(hwnd) != 0 {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }
}
#[cfg(not(windows))]
fn show_running() {}
