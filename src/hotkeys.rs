//! Global (system-wide) hotkeys. They fire even while you're in a game or
//! Discord; the handler runs on the UI thread's message pump, so it works
//! while MoneyBoard is minimized.

use crate::audio::Shared;
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
pub enum Action {
    Clip,
    StopAll,
    VoiceToggle,
    Pad { id: u64, data: Arc<Vec<f32>>, gain: f32 },
}

pub type PendingClips = Arc<Mutex<Vec<(Vec<f32>, Vec<f32>, u64)>>>;

pub struct Hotkeys {
    manager: Option<GlobalHotKeyManager>,
    registered: Vec<HotKey>,
    map: Arc<Mutex<HashMap<u32, Action>>>,
}

impl Hotkeys {
    pub fn new(shared: Arc<Shared>, pending: PendingClips, ctx: egui::Context) -> Self {
        let manager = GlobalHotKeyManager::new().ok();
        let map: Arc<Mutex<HashMap<u32, Action>>> = Default::default();
        let m = map.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
            if e.state != HotKeyState::Pressed {
                return;
            }
            let action = m.lock().get(&e.id).cloned();
            match action {
                Some(Action::Clip) => {
                    pending.lock().push(shared.snapshot());
                    ctx.request_repaint();
                }
                Some(Action::StopAll) => shared.stop_all(),
                Some(Action::VoiceToggle) => {
                    shared.voice_on.fetch_xor(true, std::sync::atomic::Ordering::AcqRel);
                    ctx.request_repaint();
                }
                Some(Action::Pad { id, data, gain }) => {
                    if shared.is_playing(id) {
                        shared.stop_tag(id);
                    } else {
                        shared.play(id, data, gain, true, true);
                    }
                    ctx.request_repaint();
                }
                None => {}
            }
        }));
        Self { manager, registered: Vec::new(), map }
    }

    /// Replace all bindings. Returns errors for keys that couldn't be bound.
    pub fn set(&mut self, binds: Vec<(String, Action)>) -> Vec<String> {
        let mut errs = Vec::new();
        let Some(mgr) = &self.manager else {
            return vec!["Global hotkeys unavailable".into()];
        };
        for hk in self.registered.drain(..) {
            let _ = mgr.unregister(hk);
        }
        let mut map = self.map.lock();
        map.clear();
        for (s, action) in binds {
            if s.trim().is_empty() {
                continue;
            }
            match s.parse::<HotKey>() {
                Ok(hk) => {
                    if map.contains_key(&hk.id()) {
                        errs.push(format!("Hotkey {s} is bound twice"));
                        continue;
                    }
                    match mgr.register(hk) {
                        Ok(()) => {
                            self.registered.push(hk);
                            map.insert(hk.id(), action);
                        }
                        Err(e) => errs.push(format!("Hotkey {s}: {e}")),
                    }
                }
                Err(e) => errs.push(format!("Hotkey {s}: {e}")),
            }
        }
        errs
    }
}

/// Turn an egui key press into a string global-hotkey can parse, e.g. "ctrl+shift+F9".
pub fn combo_string(key: egui::Key, m: egui::Modifiers) -> Option<String> {
    let mut parts = Vec::new();
    if m.ctrl || m.command {
        parts.push("ctrl".to_string());
    }
    if m.shift {
        parts.push("shift".to_string());
    }
    if m.alt {
        parts.push("alt".to_string());
    }
    let name = match key {
        egui::Key::ArrowUp => "ArrowUp".to_string(),
        egui::Key::ArrowDown => "ArrowDown".to_string(),
        egui::Key::ArrowLeft => "ArrowLeft".to_string(),
        egui::Key::ArrowRight => "ArrowRight".to_string(),
        k => k.name().to_string(),
    };
    parts.push(name);
    let s = parts.join("+");
    s.parse::<HotKey>().ok().map(|_| s)
}

pub fn pretty(s: &str) -> String {
    if s.is_empty() {
        return "—".into();
    }
    s.split('+')
        .map(|p| match p {
            "ctrl" => "Ctrl".to_string(),
            "shift" => "Shift".to_string(),
            "alt" => "Alt".to_string(),
            other => other.strip_prefix("Key").or_else(|| other.strip_prefix("Digit")).unwrap_or(other).to_string(),
        })
        .collect::<Vec<_>>()
        .join(" + ")
}
