#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(float_literal_f32_fallback)]

mod app;
mod audio;
mod editor;
mod fx;
mod hotkeys;
mod install;
mod online;
#[path = "../apo/src/proto.rs"]
mod proto;
mod theme;
mod transcribe;

use std::path::PathBuf;

pub fn app_dir() -> PathBuf {
    let d = dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("MoneyBoard");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn sounds_dir() -> PathBuf {
    let d = app_dir().join("sounds");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn main() -> eframe::Result<()> {
    if let Some(code) = install::handle_cli() {
        std::process::exit(code); // elevated helper mode (hook / unhook)
    }
    if already_running() {
        // two copies would each save their own board and erase each other's sounds
        focus_existing();
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MoneyBoard")
            .with_inner_size([1240.0, 800.0])
            .with_min_inner_size([960.0, 600.0])
            .with_drag_and_drop(true)
            .with_icon(std::sync::Arc::new(icon())),
        ..Default::default()
    };
    eframe::run_native("MoneyBoard", options, Box::new(|cc| Ok(Box::new(app::App::new(cc)))))
}

/// True if another MoneyBoard window is already open in this session.
fn already_running() -> bool {
    use windows::core::w;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;
    unsafe {
        let h = CreateMutexW(None, false, w!("Local\\MoneyBoard.SingleInstance"));
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        std::mem::forget(h); // held until this process exits
        exists
    }
}

fn focus_existing() {
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE};
    unsafe {
        if let Ok(h) = FindWindowW(None, w!("MoneyBoard")) {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
        }
    }
}

/// Green rounded-square app icon with a "$", drawn in code.
fn icon() -> egui::IconData {
    const N: usize = 64;
    let mut rgba = vec![0u8; N * N * 4];
    // 7-wide x 11-tall "$" bitmap
    const GLYPH: [&str; 11] = ["...#...", ".#####.", "##.#...", "##.#...", ".####..", "...###.", "...#.##", "...#.##", "#####..", "...#...", "......."];
    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let r = 14.0;
            let cx = fx.clamp(r, N as f32 - r);
            let cy = fy.clamp(r, N as f32 - r);
            let inside = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt() <= r;
            let i = (y * N + x) * 4;
            if inside {
                let gx = (x as i32 - 11) / 6;
                let gy = (y as i32 - 1) / 6;
                let on = (0..7).contains(&gx) && (0..11).contains(&gy) && GLYPH[gy as usize].as_bytes()[gx as usize] == b'#';
                let c = if on { [6, 22, 13] } else { [52, 222, 128] };
                rgba[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
    }
    egui::IconData { rgba, width: N as u32, height: N as u32 }
}
