use crate::audio::{self, Shared, Streams, SR, TAG_PREVIEW};

/// playback tag for the "Play all" mix
const TAG_ALL: u64 = u64::MAX - 1;
use crate::editor::{fmt_t, Clip, EditorAction};
use crate::fx::{self, Fx};
use crate::hotkeys::{self, Action, Hotkeys, PendingClips};
use crate::install;
use crate::online::{self, Feed, Then};
use crate::theme::{self, *};
use crate::transcribe::{self, Job, LiveCfg, Msg, Transcriber};
use egui::{pos2, vec2, Align2, Color32, FontId, Rect, RichText, Rounding, Sense, Stroke};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

// ---------------------------------------------------------------- config

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct PadCfg {
    pub id: u64,
    pub name: String,
    pub file: String,
    pub volume: f32,
    pub hotkey: String,
    pub color: [u8; 3],
    pub fx: Fx,
    /// folder name ("" = not in a folder)
    pub folder: String,
    /// where it came from (MyInstants URL), if downloaded
    pub source: String,
}

impl Default for PadCfg {
    fn default() -> Self {
        Self { id: 0, name: String::new(), file: String::new(), volume: 1.0, hotkey: String::new(), color: PAD_COLORS[0], fx: Fx::default(), folder: String::new(), source: String::new() }
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    pub mic: String,
    pub capture_desktop: bool,
    pub monitor_enabled: bool,
    pub board_vol: f32,
    pub monitor_vol: f32,
    pub buffer_secs: u32,
    pub clip_mic: bool,
    pub clip_desktop: bool,
    pub clip_hotkey: String,
    pub stop_hotkey: String,
    pub model: String,
    pub live_captions: bool,
    /// soften "Play all" with a limiter (off = raw, clipping chaos)
    pub play_all_limiter: bool,
    pub folders: Vec<String>,
    pub voice: fx::VoiceCfg,
    pub voice_hotkey: String,
    /// header 🎧 button: sounds silent in your own headphones
    pub monitor_muted: bool,
    pub pads: Vec<PadCfg>,
    pub next_id: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mic: String::new(),
            capture_desktop: true,
            monitor_enabled: true,
            board_vol: 1.0,
            monitor_vol: 0.6,
            buffer_secs: 30,
            clip_mic: true,
            clip_desktop: true,
            clip_hotkey: "ctrl+shift+KeyC".into(),
            stop_hotkey: "ctrl+shift+KeyX".into(),
            model: "base.en".into(),
            live_captions: true,
            play_all_limiter: true,
            folders: Vec::new(),
            voice: fx::VoiceCfg { pitch: 8.0, ..Default::default() },
            voice_hotkey: "ctrl+shift+KeyV".into(),
            monitor_muted: false,
            pads: Vec::new(),
            next_id: 1,
        }
    }
}

fn config_path() -> PathBuf {
    crate::app_dir().join("config.json")
}

fn config_mtime() -> Option<std::time::SystemTime> {
    std::fs::metadata(config_path()).and_then(|m| m.modified()).ok()
}

fn load_config() -> Config {
    let path = config_path();
    let Ok(text) = std::fs::read_to_string(&path) else { return Config::default() };
    // tolerate a UTF-8 BOM (Notepad / PowerShell add one when editing)
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(c) => c,
        Err(_) => {
            // never let an unreadable file get overwritten by an empty board
            let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let _ = std::fs::copy(&path, path.with_file_name(format!("config.unreadable-{stamp}.json")));
            Config::default()
        }
    }
}

// ---------------------------------------------------------------- app

struct Pad {
    cfg: PadCfg,
    raw: Option<Arc<Vec<f32>>>,
    data: Option<Arc<Vec<f32>>>,
    err: bool,
}

impl Pad {
    fn rerender(&mut self) {
        // no effects: share the original instead of keeping a second copy
        self.data = self.raw.as_ref().map(|r| if self.cfg.fx.is_plain() { r.clone() } else { Arc::new(fx::render(r, &self.cfg.fx)) });
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Capture {
    Clip,
    Stop,
    Voice,
    Pad(u64),
}

pub struct App {
    cfg: Config,
    shared: Arc<Shared>,
    streams: Streams,
    hotkeys: Hotkeys,
    pending: PendingClips,
    tr: Transcriber,
    pads: Vec<Pad>,
    clips: Vec<Clip>,
    open_clip: Option<u64>,
    next_clip: u64,
    selected: Option<u64>,
    fx_pending: bool,
    capture: Option<Capture>,
    stream_errs: Vec<String>,
    hotkey_errs: Vec<String>,
    live_status: String,
    toast: Option<(String, Instant)>,
    dirty: bool,
    mics: Vec<install::Mic>,
    default_mic: Option<String>,
    hooked: Option<String>,
    last_hook_check: Instant,
    hook_rx: Option<crossbeam_channel::Receiver<Result<(), String>>>,
    show_settings: bool,
    show_setup: bool,
    search: String,
    show_voice: bool,
    /// folder tab being shown (None = All)
    tab: Option<String>,
    /// (old name, edited name) while renaming a folder tab
    renaming_folder: Option<(String, String)>,
    /// board file's modified time when we last read/wrote it
    disk_stamp: Option<std::time::SystemTime>,
    /// files of sounds deleted in this window (don't re-adopt them)
    deleted_files: std::collections::HashSet<String>,
    // ---- online (MyInstants)
    view_online: bool,
    online: online::Online,
    feed: Feed,
    online_items: Vec<online::Item>,
    online_page: u32,
    online_more: bool,
    online_busy: bool,
    online_err: Option<String>,
    online_query: String,
    online_cache: std::collections::HashMap<String, online::Loaded>,
    online_loading: std::collections::HashSet<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext) -> Self {
        theme::apply(&cc.egui_ctx);
        let cfg = load_config();
        let (mics, default_mic) = install::list_mics();
        let shared = Shared::new(cfg.buffer_secs);
        let pending: PendingClips = Default::default();
        let hotkeys = Hotkeys::new(shared.clone(), pending.clone(), cc.egui_ctx.clone());
        let tr = Transcriber::spawn(
            cc.egui_ctx.clone(),
            shared.clone(),
            LiveCfg { enabled: cfg.live_captions, model: cfg.model.clone(), use_mic: cfg.clip_mic, use_desk: cfg.clip_desktop },
        );
        let pads = cfg
            .pads
            .iter()
            .cloned()
            .map(|c| {
                let raw = audio::decode_file(Path::new(&c.file)).ok().map(Arc::new);
                let mut p = Pad { err: raw.is_none(), cfg: c, raw, data: None };
                p.rerender();
                p
            })
            .collect();
        let hooked = install::hooked_mic();
        let mut app = Self {
            cfg,
            shared,
            streams: Streams::default(),
            hotkeys,
            pending,
            tr,
            pads,
            clips: Vec::new(),
            open_clip: None,
            next_clip: 1,
            selected: None,
            fx_pending: false,
            capture: None,
            stream_errs: Vec::new(),
            hotkey_errs: Vec::new(),
            live_status: String::new(),
            toast: None,
            dirty: false,
            mics,
            default_mic,
            show_setup: hooked.is_none() && !std::env::args().any(|a| a == "--settings"),
            hooked,
            last_hook_check: Instant::now(),
            hook_rx: None,
            show_settings: std::env::args().any(|a| a == "--settings"),
            search: String::new(),
            show_voice: std::env::args().any(|a| a == "--voice"),
            tab: None,
            renaming_folder: None,
            disk_stamp: config_mtime(),
            deleted_files: Default::default(),
            view_online: std::env::args().any(|a| a == "--online"),
            online: online::Online::new(cc.egui_ctx.clone()),
            feed: Feed::Trending,
            online_items: Vec::new(),
            online_page: 0,
            online_more: false,
            online_busy: false,
            online_err: None,
            online_query: String::new(),
            online_cache: Default::default(),
            online_loading: Default::default(),
        };
        // folders referenced by sounds but missing from the list
        for p in &app.pads {
            if !p.cfg.folder.is_empty() && !app.cfg.folders.contains(&p.cfg.folder) {
                app.cfg.folders.push(p.cfg.folder.clone());
            }
        }
        if app.view_online {
            app.load_feed(Feed::Trending);
        }
        app.apply_live();
        app.rebuild_streams();
        app.sync_hotkeys();
        app
    }

    // ------------------------------------------------------------ plumbing

    fn apply_live(&self) {
        let s = &self.shared;
        s.set_board_vol(self.cfg.board_vol);
        s.set_monitor_vol(self.cfg.monitor_vol);
        s.mon_muted.store(self.cfg.monitor_muted, Ordering::Relaxed);
        s.set_buffer_secs(self.cfg.buffer_secs);
        *self.tr.live_cfg.lock() = LiveCfg { enabled: self.cfg.live_captions, model: self.cfg.model.clone(), use_mic: self.cfg.clip_mic, use_desk: self.cfg.clip_desktop };
    }

    fn rebuild_streams(&mut self) {
        let c = &self.cfg;
        self.stream_errs = self.streams.rebuild(&self.shared, &c.mic, c.capture_desktop, c.monitor_enabled);
    }

    fn selected_mic(&self) -> Option<install::Mic> {
        if self.cfg.mic.is_empty() {
            let g = self.default_mic.clone()?;
            self.mics.iter().find(|m| m.guid == g).cloned()
        } else {
            self.mics.iter().find(|m| m.name == self.cfg.mic).cloned()
        }
    }

    fn start_hook(&mut self, ctx: &egui::Context, args: String) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = install::run_elevated(&args).map_err(|e| {
                let d = install::last_error();
                if d.is_empty() || d == "ok" {
                    format!("{e:#}")
                } else {
                    d
                }
            });
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.hook_rx = Some(rx);
    }

    fn hook_selected(&mut self, ctx: &egui::Context) {
        if let Some(m) = self.selected_mic() {
            self.start_hook(ctx, format!("--hook {}", m.guid));
        } else {
            self.toast("No microphone found");
        }
    }

    fn sync_hotkeys(&mut self) {
        let mut binds = vec![
            (self.cfg.clip_hotkey.clone(), Action::Clip),
            (self.cfg.stop_hotkey.clone(), Action::StopAll),
            (self.cfg.voice_hotkey.clone(), Action::VoiceToggle),
        ];
        for p in &self.pads {
            if let Some(d) = &p.data {
                binds.push((p.cfg.hotkey.clone(), Action::Pad { id: p.cfg.id, data: d.clone(), gain: p.cfg.volume }));
            }
        }
        self.hotkey_errs = self.hotkeys.set(binds);
    }

    fn save(&mut self) {
        // another MoneyBoard (e.g. an older exe) may have written the board since
        // we last looked: merge its sounds in first instead of overwriting them
        self.adopt_external();
        self.cfg.pads = self.pads.iter().map(|p| p.cfg.clone()).collect();
        if let Ok(s) = serde_json::to_string_pretty(&self.cfg) {
            let _ = std::fs::write(config_path(), s);
        }
        self.disk_stamp = config_mtime();
        self.dirty = false;
    }

    /// If the board file changed under us, add any sounds it has that we don't.
    fn adopt_external(&mut self) {
        let stamp = config_mtime();
        if stamp.is_none() || stamp == self.disk_stamp {
            return;
        }
        self.disk_stamp = stamp;
        let disk = load_config();
        let key = |f: &str| f.to_lowercase();
        let have: std::collections::HashSet<String> = self.pads.iter().map(|p| key(&p.cfg.file)).collect();
        let mut added = 0;
        for mut c in disk.pads {
            if have.contains(&key(&c.file)) || self.deleted_files.contains(&key(&c.file)) {
                continue;
            }
            if self.pads.iter().any(|p| p.cfg.id == c.id) {
                c.id = self.cfg.next_id;
                self.cfg.next_id += 1;
            }
            self.cfg.next_id = self.cfg.next_id.max(c.id + 1);
            let raw = audio::decode_file(Path::new(&c.file)).ok().map(Arc::new);
            let mut pad = Pad { err: raw.is_none(), cfg: c, raw, data: None };
            pad.rerender();
            self.pads.push(pad);
            added += 1;
        }
        for f in disk.folders {
            if !self.cfg.folders.contains(&f) {
                self.cfg.folders.push(f);
            }
        }
        if added > 0 {
            self.sync_hotkeys();
            self.dirty = true;
            self.toast(format!("Picked up {added} sound(s) saved by another MoneyBoard window"));
        }
    }

    fn toast(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), Instant::now()));
    }

    fn add_pad(&mut self, name: String, file: PathBuf, data: Vec<f32>) -> u64 {
        let id = self.cfg.next_id;
        self.cfg.next_id += 1;
        let color = PAD_COLORS[(id as usize) % PAD_COLORS.len()];
        let raw = Arc::new(data);
        self.pads.push(Pad {
            cfg: PadCfg { id, name, file: file.to_string_lossy().into(), color, folder: self.tab.clone().unwrap_or_default(), ..Default::default() },
            data: Some(raw.clone()),
            raw: Some(raw),
            err: false,
        });
        self.dirty = true;
        self.sync_hotkeys();
        id
    }

    fn import_file(&mut self, path: &Path) {
        match audio::decode_file(path) {
            Ok(data) => {
                let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Sound".into());
                let ext = path.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_default();
                let dest = unique_path(&crate::sounds_dir(), &sanitize(&stem), &ext);
                let file = if std::fs::copy(path, &dest).is_ok() { dest } else { path.to_path_buf() };
                self.add_pad(stem.clone(), file, data);
                self.toast(format!("Added “{stem}”"));
            }
            Err(_) => self.toast(format!("Couldn't open {}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())),
        }
    }

    fn take_clip(&mut self, mic: Vec<f32>, desk: Vec<f32>, end: u64) {
        let id = self.next_clip;
        self.next_clip += 1;
        let len = mic.len().max(desk.len()) as u64;
        let start = end.saturating_sub(len);
        let mut clip = Clip::new(id, format!("{}s replay", len / SR as u64), mic, desk, self.cfg.clip_mic, self.cfg.clip_desktop);
        if self.cfg.live_captions {
            // most words are already transcribed in the background; only do the tail
            let (words, committed) = self.tr.words_in(start, end);
            clip.words = Some(words);
            let from = committed.clamp(start, end);
            if end > from + SR as u64 * 3 / 10 {
                let off = ((from - start) as usize).min(clip.mix.len());
                let _ = self.tr.tx.send(Job { clip_id: id, audio48k: Arc::new(clip.mix[off..].to_vec()), offset: off as f32 / SR as f32, append: true, model: self.cfg.model.clone() });
                clip.tail_pending = true;
            }
        } else {
            self.send_full(&clip);
        }
        self.clips.insert(0, clip);
        self.clips.truncate(6);
        self.open_clip = Some(id);
    }

    fn send_full(&self, clip: &Clip) {
        self.tr.download_progress.store(0, Ordering::Relaxed);
        let _ = self.tr.tx.send(Job { clip_id: clip.id, audio48k: clip.mix.clone(), offset: 0.0, append: false, model: self.cfg.model.clone() });
    }

    fn play_pad(&self, id: u64) {
        if let Some(p) = self.pads.iter().find(|p| p.cfg.id == id) {
            if let Some(d) = &p.data {
                if self.shared.is_playing(id) {
                    self.shared.stop_tag(id);
                } else {
                    self.shared.play(id, d.clone(), p.cfg.volume, true, true);
                }
            }
        }
    }

    /// Mix every sound on the board (with its effects and volume) into one
    /// track and play it. Limited so 40 sounds at once stay loud, not mush.
    fn play_all(&mut self) {
        let tab = self.tab.clone();
        let tracks: Vec<(Arc<Vec<f32>>, f32)> = self
            .pads
            .iter()
            .filter(|p| tab.as_ref().map(|t| &p.cfg.folder == t).unwrap_or(true))
            .filter_map(|p| p.data.clone().map(|d| (d, p.cfg.volume)))
            .collect();
        if tracks.is_empty() {
            self.toast("No sounds to play");
            return;
        }
        let max_len = crate::proto::SLOT_CAP; // the mic hook plays up to 60 s per sound
        let len = tracks.iter().map(|(d, _)| d.len()).max().unwrap_or(0).min(max_len);
        let mut mix = vec![0.0f32; len];
        for (d, g) in &tracks {
            for (m, &x) in mix.iter_mut().zip(d.iter()) {
                *m += x * g;
            }
        }
        if self.cfg.play_all_limiter {
            // tame the sum (more sounds -> more headroom), then a soft limiter
            let pre = 1.6 / (tracks.len() as f32).sqrt().max(1.0);
            for m in mix.iter_mut() {
                *m = (*m * pre).tanh() * 0.95;
            }
        } else {
            // raw: everything at full volume, hard-clipped at the mic's max
            for m in mix.iter_mut() {
                *m = m.clamp(-1.0, 1.0);
            }
        }
        self.shared.play(TAG_ALL, Arc::new(mix), 1.0, true, true);
        match &self.tab {
            Some(t) => self.toast(format!("😈 Playing all {} sounds in {t}", tracks.len())),
            None => self.toast(format!("😈 Playing all {} sounds", tracks.len())),
        }
    }

    fn pad_idx(&self, id: u64) -> Option<usize> {
        self.pads.iter().position(|p| p.cfg.id == id)
    }

    // ------------------------------------------------------------ header

    fn header(&mut self, ctx: &egui::Context) {
        let live = self.shared.apo.lock().live();
        egui::TopBottomPanel::top("header").show_separator_line(false)
            .exact_height(70.0)
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin { left: 22.0, right: 22.0, top: 16.0, bottom: 8.0 }))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                    ui.painter().rect_filled(r, Rounding::same(11.0), GREEN);
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, "$", bold(22.0), ON_ACCENT);
                    ui.add_space(4.0);
                    ui.label(RichText::new("MoneyBoard").font(bold(21.0)));
                    ui.add_space(14.0);

                    let r = if live {
                        pill(ui, "Live in your mic", GREEN, CARD).on_hover_text("Anything using your mic hears your sounds")
                    } else if self.hooked.is_some() {
                        pill(ui, "Ready", BLUE, CARD).on_hover_text("Goes live when an app starts using your mic")
                    } else {
                        pill(ui, "Set up your mic", GOLD, CARD)
                    };
                    if r.clicked() {
                        if self.hooked.is_none() {
                            self.show_setup = true;
                        } else {
                            self.show_settings = true;
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("⚙").size(17.0)).fill(CARD).min_size(vec2(38.0, 36.0))).on_hover_text("Settings").clicked() {
                            self.show_settings = true;
                        }
                        let muted = self.cfg.monitor_muted || !self.cfg.monitor_enabled;
                        let hb = egui::Button::new(RichText::new(if muted { "🔇" } else { "🎧" }).size(16.0).color(if muted { RED } else { TEXT }))
                            .fill(if muted { RED.gamma_multiply(0.15) } else { CARD })
                            .min_size(vec2(38.0, 36.0));
                        let tip = if muted { "Sounds are muted for you (others still hear them). Click to hear them." } else { "You hear your sounds. Click to mute them just for you." };
                        if ui.add(hb).on_hover_text(tip).clicked() {
                            if !self.cfg.monitor_enabled {
                                // was switched off in Settings: turn hearing back on
                                self.cfg.monitor_enabled = true;
                                self.cfg.monitor_muted = false;
                                self.rebuild_streams();
                            } else {
                                self.cfg.monitor_muted = !self.cfg.monitor_muted;
                            }
                            self.apply_live();
                            self.dirty = true;
                            self.toast(if self.cfg.monitor_muted { "🔇 Muted for you — everyone else still hears your sounds" } else { "🎧 You'll hear your sounds again" });
                        }
                        if ui
                            .add(egui::Button::new(RichText::new("⏹").size(15.0)).fill(CARD).min_size(vec2(38.0, 36.0)))
                            .on_hover_text(format!("Stop all sounds  ({})", hotkeys::pretty(&self.cfg.stop_hotkey)))
                            .clicked()
                        {
                            self.shared.stop_all();
                        }
                        let chaos = self.shared.is_playing(TAG_ALL);
                        let b = egui::Button::new(RichText::new(if chaos { "⏹  Stop chaos" } else { "😈  Play all" }).font(bold(14.5)).color(if chaos { BG } else { RED }))
                            .fill(if chaos { RED } else { CARD })
                            .rounding(Rounding::same(10.0))
                            .min_size(vec2(0.0, 36.0));
                        if ui.add(b).on_hover_text("Every sound on the board at once").clicked() {
                            if chaos {
                                self.shared.stop_tag(TAG_ALL);
                            } else {
                                self.play_all();
                            }
                        }
                        let von = self.shared.voice_on.load(Ordering::Relaxed);
                        let vlabel = if von {
                            let name = fx::voice_presets().into_iter().find(|p| p.2 == self.cfg.voice).map(|p| p.1).unwrap_or("Custom");
                            format!("🎤  {name}")
                        } else {
                            "🎤  Voice".to_string()
                        };
                        let vb = egui::Button::new(RichText::new(vlabel).font(bold(14.5)).color(if von { BG } else { BLUE }))
                            .fill(if von { BLUE } else { CARD })
                            .rounding(Rounding::same(10.0))
                            .min_size(vec2(0.0, 36.0));
                        if ui.add(vb).on_hover_text(format!("Voice changer  ({} toggles it)", hotkeys::pretty(&self.cfg.voice_hotkey))).clicked() {
                            self.show_voice = !self.show_voice;
                            self.selected = None;
                        }
                        let clip_btn = egui::Button::new(
                            RichText::new(format!("✂  Clip it   {}", hotkeys::pretty(&self.cfg.clip_hotkey))).font(bold(14.5)).color(ON_ACCENT),
                        )
                        .fill(GREEN)
                        .rounding(Rounding::same(10.0))
                        .min_size(vec2(0.0, 36.0));
                        if ui.add(clip_btn).on_hover_text("Grab the last few seconds").clicked() {
                            let (m, d, e) = self.shared.snapshot();
                            self.take_clip(m, d, e);
                        }
                    });
                });
            });
    }

    // ------------------------------------------------------------ replay strip

    fn replay_strip(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("replay").show_separator_line(false)
            .exact_height(128.0)
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin { left: 22.0, right: 22.0, top: 6.0, bottom: 10.0 }))
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click());
                let p = ui.painter_at(rect);
                p.rect_filled(rect, Rounding::same(16.0), if resp.hovered() { CARD_HI } else { CARD });

                // left label
                let lx = rect.left() + 20.0;
                p.text(pos2(lx, rect.top() + 18.0), Align2::LEFT_TOP, "INSTANT REPLAY", bold(11.0), DIM);
                p.text(pos2(lx, rect.top() + 36.0), Align2::LEFT_TOP, format!("Last {}s", self.cfg.buffer_secs), bold(22.0), TEXT);
                let sub = if resp.hovered() { "click to clip".to_string() } else { hotkeys::pretty(&self.cfg.clip_hotkey) };
                p.text(pos2(lx, rect.top() + 68.0), Align2::LEFT_TOP, sub, FontId::proportional(12.5), if resp.hovered() { GREEN } else { DIM });

                // waveform
                let wave = Rect::from_min_max(pos2(rect.left() + 170.0, rect.top() + 14.0), pos2(rect.right() - 18.0, rect.bottom() - 34.0));
                let secs = self.cfg.buffer_secs as usize;
                let n_src = secs * audio::PEAKS_PER_SEC;
                let mut peaks = self.shared.mic.lock().peaks_last(n_src);
                if self.cfg.capture_desktop {
                    for (a, b) in peaks.iter_mut().zip(self.shared.desk.lock().peaks_last(n_src)) {
                        *a = a.max(b);
                    }
                }
                let bar_w = 3.0;
                let gap = 2.0;
                let bars = ((wave.width() / (bar_w + gap)) as usize).max(1);
                let per = (n_src as f32 / bars as f32).max(1.0);
                for i in 0..bars {
                    let a = (i as f32 * per) as usize;
                    let b = (((i + 1) as f32 * per) as usize).clamp(a + 1, n_src);
                    let v = peaks[a.min(n_src - 1)..b].iter().fold(0.0f32, |m, &x| m.max(x));
                    let h = (v.sqrt() * wave.height()).clamp(2.0, wave.height());
                    let x = wave.left() + i as f32 * (bar_w + gap);
                    let t = i as f32 / bars as f32;
                    let c = GREEN.gamma_multiply(0.25 + 0.75 * t);
                    p.rect_filled(Rect::from_center_size(pos2(x + bar_w / 2.0, wave.center().y), vec2(bar_w, h)), Rounding::same(1.5), c);
                }

                // live captions under the waveform, positioned in time
                let cap_y = rect.bottom() - 20.0;
                let now = self.shared.now_abs();
                let span = (secs as u64) * SR as u64;
                let t0 = now.saturating_sub(span);
                let mut last_x = wave.left() - 10.0;
                let live = self.tr.live.lock();
                let mut any = false;
                for w in live.words.iter().filter(|w| w.a >= t0) {
                    let x = wave.left() + (w.a - t0) as f32 / span as f32 * wave.width();
                    if x < last_x + 4.0 {
                        continue;
                    }
                    let age = (now.saturating_sub(w.b)) as f32 / span as f32;
                    let g = p.layout_no_wrap(w.text.clone(), FontId::proportional(12.5), TEXT.gamma_multiply((1.0 - age).clamp(0.25, 1.0)));
                    if x + g.size().x > wave.right() {
                        break;
                    }
                    last_x = x + g.size().x;
                    p.galley(pos2(x, cap_y - g.size().y / 2.0), g, TEXT);
                    any = true;
                }
                drop(live);
                if !any {
                    let dl = self.tr.download_progress.load(Ordering::Relaxed);
                    let msg = if !self.cfg.live_captions {
                        "live captions off".to_string()
                    } else if dl > 0 && dl < 1000 {
                        format!("downloading speech model… {:.0}%", dl as f32 / 10.0)
                    } else if !self.live_status.is_empty() {
                        self.live_status.clone()
                    } else {
                        "captions show up here as people talk".to_string()
                    };
                    p.text(pos2(wave.left(), cap_y), Align2::LEFT_CENTER, msg, FontId::proportional(12.0), FAINT);
                }
                if resp.clicked() {
                    let (m, d, e) = self.shared.snapshot();
                    self.take_clip(m, d, e);
                }
            });
    }

    // ------------------------------------------------------------ board

    fn board(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            for (online, label) in [(false, "Your sounds"), (true, "🌐 Online")] {
                let on = self.view_online == online;
                // drawn by hand so it behaves like a button (hand cursor, no text selection)
                let g = ui.painter().layout_no_wrap(label.to_string(), bold(19.0), TEXT);
                let (rr, r) = ui.allocate_exact_size(g.size() + vec2(16.0, 10.0), Sense::click());
                let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
                if r.hovered() && !on {
                    ui.painter().rect_filled(rr, Rounding::same(10.0), CARD);
                }
                let color = if on { TEXT } else if r.hovered() { DIM } else { FAINT };
                ui.painter().galley_with_override_text_color(rr.min + vec2(8.0, 5.0), g, color);
                if on {
                    ui.painter().rect_filled(Rect::from_min_size(pos2(rr.left() + 8.0, rr.bottom()), vec2(rr.width() - 16.0, 3.0)), Rounding::same(2.0), GREEN);
                }
                if r.clicked() && !on {
                    self.view_online = online;
                    if online && self.online_items.is_empty() && !self.online_busy {
                        self.load_feed(Feed::Trending);
                    }
                }
                ui.add_space(10.0);
            }
            if self.view_online {
                return;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::ghost_button(ui, "+  Add sounds").clicked() {
                    self.pick_files();
                }
                ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("🔍  Search").desired_width(200.0).margin(vec2(10.0, 6.0)));
            });
        });
        if self.view_online {
            self.online_view(ui);
            return;
        }
        ui.add_space(6.0);
        self.folder_tabs(ui);
        ui.add_space(8.0);

        let q = self.search.to_lowercase();
        let tab = self.tab.clone();
        let visible: Vec<usize> = (0..self.pads.len())
            .filter(|&i| tab.as_ref().map(|t| &self.pads[i].cfg.folder == t).unwrap_or(true))
            .filter(|&i| q.is_empty() || self.pads[i].cfg.name.to_lowercase().contains(&q))
            .collect();
        let card = vec2(214.0, 128.0);
        let gap = 12.0;
        let cols = ((ui.available_width() + gap) / (card.x + gap)).floor().max(1.0) as usize;
        let mut play: Option<u64> = None;
        let mut edit: Option<u64> = None;
        let mut add = false;

        egui::ScrollArea::vertical().id_salt("board").auto_shrink([false, false]).show(ui, |ui| {
            if self.pads.is_empty() {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("No sounds yet").font(bold(20.0)));
                    ui.add_space(4.0);
                    ui.label(RichText::new(format!("Hit {} when someone says something funny,\ngrab the words, and it lands here.", hotkeys::pretty(&self.cfg.clip_hotkey))).color(DIM));
                    ui.label(RichText::new("Or drop MP3s anywhere on this window.").color(DIM));
                    ui.add_space(14.0);
                    if theme::accent_button(ui, "+  Add sounds").clicked() {
                        add = true;
                    }
                });
                return;
            }
            let rows = (visible.len() + 1).div_ceil(cols);
            for r in 0..rows {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for c in 0..cols {
                        let k = r * cols + c;
                        if k < visible.len() {
                            let i = visible[k];
                            let (rect, resp) = ui.allocate_exact_size(card, Sense::click_and_drag());
                            let id = self.pads[i].cfg.id;
                            resp.dnd_set_drag_payload(id); // drag onto a folder tab to move it
                            let edit_rect = Rect::from_center_size(rect.right_top() + vec2(-62.0, 26.0), vec2(26.0, 26.0));
                            let hovering_edit = resp.hover_pos().map(|p| edit_rect.contains(p)).unwrap_or(false);
                            self.draw_pad(ui, i, rect, &resp, hovering_edit, edit_rect);
                            if resp.clicked() {
                                if hovering_edit {
                                    edit = Some(id);
                                } else {
                                    play = Some(id);
                                }
                            }
                            if resp.secondary_clicked() {
                                edit = Some(id);
                            }
                        } else if k == visible.len() {
                            let (rect, resp) = ui.allocate_exact_size(card, Sense::click());
                            let p = ui.painter();
                            let col = if resp.hovered() { GREEN } else { FAINT };
                            let r = rect.shrink(1.0);
                            let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
                            p.extend(egui::Shape::dashed_line(&pts, Stroke::new(1.5, col), 6.0, 5.0));
                            p.text(rect.center() - vec2(0.0, 10.0), Align2::CENTER_CENTER, "+", bold(26.0), col);
                            p.text(rect.center() + vec2(0.0, 20.0), Align2::CENTER_CENTER, "Add MP3 / WAV", FontId::proportional(13.0), col);
                            if resp.clicked() {
                                add = true;
                            }
                        }
                    }
                });
                ui.add_space(gap - 8.0);
            }
        });

        if add {
            self.pick_files();
        }
        if let Some(id) = play {
            self.play_pad(id);
        }
        if let Some(id) = edit {
            self.selected = if self.selected == Some(id) { None } else { Some(id) };
            self.show_voice = false;
        }
        // floating name while dragging a sound
        let really_dragging = ui.input(|i| i.pointer.is_decidedly_dragging());
        if let Some(id) = egui::DragAndDrop::payload::<u64>(ui.ctx()).filter(|_| really_dragging) {
            if let (Some(pos), Some(i)) = (ui.ctx().pointer_latest_pos(), self.pad_idx(*id)) {
                let name = self.pads[i].cfg.name.clone();
                egui::Area::new(egui::Id::new("drag-ghost")).order(egui::Order::Tooltip).fixed_pos(pos + vec2(12.0, 8.0)).interactable(false).show(ui.ctx(), |ui| {
                    egui::Frame::none().fill(CARD_HI).rounding(Rounding::same(10.0)).inner_margin(egui::Margin::symmetric(12.0, 7.0)).show(ui, |ui| {
                        ui.label(RichText::new(format!("↳ {}", truncate(&name, 28))).font(bold(13.0)));
                    });
                });
            }
        }
    }

    // ------------------------------------------------------------ online (MyInstants)

    fn load_feed(&mut self, feed: Feed) {
        self.feed = feed.clone();
        self.online_items.clear();
        self.online_page = 1;
        self.online_more = false;
        self.online_err = None;
        self.online_busy = true;
        self.online.fetch_list(feed, 1);
    }

    fn online_tag(url: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        url.hash(&mut h);
        (h.finish() | (1 << 62)) & !(1 << 63) // never collides with board ids or special tags
    }

    fn online_action(&mut self, item: &online::Item, then: Then) {
        if let Some(l) = self.online_cache.get(&item.url).cloned() {
            self.online_do(item.url.clone(), item.name.clone(), then, l);
        } else if self.online_loading.insert(item.url.clone()) {
            self.online.fetch_sound(item.url.clone(), then);
        }
    }

    fn online_do(&mut self, url: String, name: String, then: Then, (bytes, pcm): online::Loaded) {
        let tag = Self::online_tag(&url);
        match then {
            Then::Play | Then::Preview => {
                if self.shared.is_playing(tag) {
                    self.shared.stop_tag(tag);
                } else {
                    self.shared.play(tag, pcm, 1.0, then == Then::Play, true);
                }
            }
            Then::Save => {
                if self.pads.iter().any(|p| p.cfg.source == url) {
                    self.toast("Already on your board");
                    return;
                }
                let ext = url.rsplit('.').next().filter(|e| e.len() <= 4).unwrap_or("mp3").to_string();
                let path = unique_path(&crate::sounds_dir(), &sanitize(&name), &ext);
                match std::fs::write(&path, bytes.as_slice()) {
                    Ok(()) => {
                        let id = self.add_pad(name.clone(), path, pcm.as_ref().clone());
                        if let Some(i) = self.pad_idx(id) {
                            self.pads[i].cfg.source = url;
                        }
                        self.dirty = true;
                        self.toast(format!("💾 “{}” saved to your board", truncate(&name, 30)));
                    }
                    Err(e) => self.toast(format!("Couldn't save: {e}")),
                }
            }
        }
    }

    fn online_view(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let mut pick: Option<Feed> = None;
            for (f, label) in [(Feed::Trending, "🔥 Trending"), (Feed::Popular, "⭐ Popular")] {
                let on = self.feed == f;
                let b = egui::Button::new(RichText::new(label).color(if on { BG } else { TEXT })).fill(if on { GREEN } else { CARD }).rounding(Rounding::same(15.0));
                if ui.add(b).clicked() {
                    pick = Some(f);
                }
            }
            let r = ui.add(egui::TextEdit::singleline(&mut self.online_query).hint_text("🔍  Search MyInstants (Enter)").desired_width(260.0).margin(vec2(10.0, 6.0)));
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !self.online_query.trim().is_empty() {
                pick = Some(Feed::Search(self.online_query.trim().to_string()));
            }
            if let Feed::Search(q) = &self.feed {
                ui.label(RichText::new(format!("results for “{q}”")).color(DIM));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.hyperlink_to(RichText::new("sounds from myinstants.com").size(12.0).color(FAINT), "https://www.myinstants.com");
            });
            if let Some(f) = pick {
                self.load_feed(f);
            }
        });
        ui.add_space(10.0);

        if let Some(e) = self.online_err.clone() {
            ui.label(RichText::new(format!("⚠ {e}")).color(GOLD));
            if ui.button("Try again").clicked() {
                let f = self.feed.clone();
                self.load_feed(f);
            }
            return;
        }
        if self.online_items.is_empty() {
            ui.horizontal(|ui| {
                if self.online_busy {
                    ui.spinner();
                    ui.label(RichText::new("Loading sounds…").color(DIM));
                } else {
                    ui.label(RichText::new("No sounds found.").color(DIM));
                }
            });
            return;
        }

        let card = vec2(214.0, 92.0);
        let gap = 12.0;
        let cols = ((ui.available_width() + gap) / (card.x + gap)).floor().max(1.0) as usize;
        let items = self.online_items.clone();
        let mut act: Option<(usize, Then)> = None;
        let mut more = false;
        egui::ScrollArea::vertical().id_salt("online").auto_shrink([false, false]).show(ui, |ui| {
            for row in items.chunks(cols).enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (c, it) in row.1.iter().enumerate() {
                        let idx = row.0 * cols + c;
                        let (rect, resp) = ui.allocate_exact_size(card, Sense::click());
                        let col = Color32::from_rgb(it.color[0], it.color[1], it.color[2]);
                        let tag = Self::online_tag(&it.url);
                        let progress = self.shared.progress(tag);
                        let loading = self.online_loading.contains(&it.url);
                        let saved = self.pads.iter().any(|p| p.cfg.source == it.url);
                        let p = ui.painter();
                        p.rect_filled(rect, Rounding::same(16.0), if resp.hovered() { CARD_HI } else { CARD });
                        if progress.is_some() {
                            p.rect_stroke(rect, Rounding::same(16.0), Stroke::new(1.5, col));
                        }
                        // big round button, MyInstants-style
                        let c0 = pos2(rect.left() + 38.0, rect.center().y);
                        p.circle_filled(c0 + vec2(0.0, 3.0), 22.0, col.gamma_multiply(0.45));
                        p.circle_filled(c0, 22.0, col);
                        let icon = if loading { "…" } else if progress.is_some() { "⏹" } else { "▶" };
                        p.text(c0, Align2::CENTER_CENTER, icon, FontId::proportional(15.0), Color32::WHITE);
                        // name
                        let nr = Rect::from_min_size(pos2(rect.left() + 70.0, rect.top() + 14.0), vec2(rect.width() - 84.0, 40.0));
                        let g = p.layout(it.name.clone(), bold(14.0), TEXT, nr.width());
                        p.with_clip_rect(nr).galley(nr.min, g, TEXT);
                        // small buttons: preview (just me) + save
                        let pv = Rect::from_center_size(pos2(rect.right() - 58.0, rect.bottom() - 20.0), vec2(28.0, 24.0));
                        let sv = Rect::from_center_size(pos2(rect.right() - 24.0, rect.bottom() - 20.0), vec2(28.0, 24.0));
                        let hp = resp.hover_pos();
                        let over = |r: Rect| hp.map(|h| r.contains(h)).unwrap_or(false);
                        p.rect_filled(pv, Rounding::same(8.0), if over(pv) { LINE } else { BG });
                        p.text(pv.center(), Align2::CENTER_CENTER, "🎧", FontId::proportional(13.0), DIM);
                        p.rect_filled(sv, Rounding::same(8.0), if over(sv) { LINE } else { BG });
                        p.text(sv.center(), Align2::CENTER_CENTER, if saved { "✔" } else { "+" }, bold(15.0), if saved { GREEN } else { TEXT });
                        if let Some(pr) = progress {
                            p.rect_filled(Rect::from_min_size(pos2(rect.left() + 16.0, rect.bottom() - 6.0), vec2((rect.width() - 32.0) * pr, 3.0)), Rounding::same(2.0), col);
                            ui.ctx().request_repaint();
                        }
                        let tip = if over(pv) {
                            "Preview — only you hear it"
                        } else if over(sv) {
                            if saved { "Already on your board" } else { "Save to your board (adds hotkeys, effects…)" }
                        } else {
                            "Play into your mic"
                        };
                        let resp = resp.on_hover_text(tip);
                        if resp.clicked() {
                            let then = if over(pv) { Then::Preview } else if over(sv) { Then::Save } else { Then::Play };
                            act = Some((idx, then));
                        }
                    }
                });
                ui.add_space(gap - 8.0);
            }
            ui.add_space(6.0);
            if self.online_busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Loading more…").color(DIM));
                });
            } else if self.online_more && theme::ghost_button(ui, "Load more").clicked() {
                more = true;
            }
        });
        if let Some((i, then)) = act {
            let it = items[i].clone();
            self.online_action(&it, then);
        }
        if more {
            self.online_busy = true;
            self.online_page += 1;
            self.online.fetch_list(self.feed.clone(), self.online_page);
        }
    }

    fn folder_tabs(&mut self, ui: &mut egui::Ui) {
        let mut select: Option<Option<String>> = None;
        let mut move_to: Option<(u64, String)> = None;
        let mut delete: Option<String> = None;
        let mut start_rename: Option<String> = None;
        let mut new_folder = false;
        let dragging = egui::DragAndDrop::has_payload_of_type::<u64>(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            let mut tabs: Vec<Option<String>> = vec![None];
            tabs.extend(self.cfg.folders.iter().cloned().map(Some));
            for t in tabs {
                // inline rename
                if let (Some(name), Some((old, edit))) = (&t, &mut self.renaming_folder) {
                    if name == old {
                        let r = ui.add(egui::TextEdit::singleline(edit).desired_width(120.0).margin(vec2(10.0, 6.0)));
                        r.request_focus();
                        if r.lost_focus() {
                            let (old, new) = self.renaming_folder.take().unwrap();
                            self.rename_folder(&old, new.trim());
                        }
                        continue;
                    }
                }
                let count = self.pads.iter().filter(|p| t.as_ref().map(|f| &p.cfg.folder == f).unwrap_or(true)).count();
                let label = format!("{}  {count}", t.clone().unwrap_or_else(|| "All".into()));
                let on = self.tab == t;
                let g = ui.painter().layout_no_wrap(label, FontId::proportional(13.5), if on { BG } else { TEXT });
                let (rect, resp) = ui.allocate_exact_size(g.size() + vec2(24.0, 14.0), Sense::click());
                let hover_drop = dragging && resp.contains_pointer();
                let fill = if on { GREEN } else if resp.hovered() || hover_drop { CARD_HI } else { CARD };
                ui.painter().rect_filled(rect, Rounding::same(15.0), fill);
                if hover_drop {
                    ui.painter().rect_stroke(rect, Rounding::same(15.0), Stroke::new(1.5, GREEN));
                }
                ui.painter().galley(rect.min + vec2(12.0, 7.0), g, TEXT);
                if let Some(id) = resp.dnd_release_payload::<u64>() {
                    move_to = Some((*id, t.clone().unwrap_or_default()));
                }
                if resp.clicked() {
                    select = Some(t.clone());
                }
                if let Some(name) = &t {
                    resp.context_menu(|ui| {
                        if ui.button("✏  Rename").clicked() {
                            start_rename = Some(name.clone());
                            ui.close_menu();
                        }
                        if ui.button(RichText::new("🗑  Delete folder").color(RED)).on_hover_text("Sounds inside stay on the board").clicked() {
                            delete = Some(name.clone());
                            ui.close_menu();
                        }
                    });
                }
            }
            let r = ui.add(egui::Button::new(RichText::new("+  Folder").color(DIM)).fill(BG).stroke(Stroke::new(1.0, LINE)).rounding(Rounding::same(15.0)));
            if r.on_hover_text("Tip: drag sounds onto a folder to move them").clicked() {
                new_folder = true;
            }
        });

        if let Some(t) = select {
            self.tab = t;
        }
        if let Some((id, folder)) = move_to {
            if let Some(i) = self.pad_idx(id) {
                let name = self.pads[i].cfg.name.clone();
                self.pads[i].cfg.folder = folder.clone();
                self.dirty = true;
                self.toast(if folder.is_empty() { format!("“{}” removed from its folder", truncate(&name, 30)) } else { format!("Moved “{}” to {folder}", truncate(&name, 30)) });
            }
        }
        if let Some(name) = start_rename {
            self.renaming_folder = Some((name.clone(), name));
        }
        if let Some(name) = delete {
            for p in self.pads.iter_mut().filter(|p| p.cfg.folder == name) {
                p.cfg.folder.clear();
            }
            self.cfg.folders.retain(|f| f != &name);
            if self.tab.as_ref() == Some(&name) {
                self.tab = None;
            }
            self.dirty = true;
        }
        if new_folder {
            let mut name = "New folder".to_string();
            let mut i = 2;
            while self.cfg.folders.contains(&name) {
                name = format!("New folder {i}");
                i += 1;
            }
            self.cfg.folders.push(name.clone());
            self.tab = Some(name.clone());
            self.renaming_folder = Some((name.clone(), name));
            self.dirty = true;
        }
    }

    fn rename_folder(&mut self, old: &str, new: &str) {
        if new.is_empty() || new == old || self.cfg.folders.iter().any(|f| f == new) {
            return;
        }
        for f in self.cfg.folders.iter_mut().filter(|f| f.as_str() == old) {
            *f = new.to_string();
        }
        for p in self.pads.iter_mut().filter(|p| p.cfg.folder == old) {
            p.cfg.folder = new.to_string();
        }
        if self.tab.as_deref() == Some(old) {
            self.tab = Some(new.to_string());
        }
        self.dirty = true;
    }

    // ------------------------------------------------------------ voice changer panel

    fn voice_panel(&mut self, ctx: &egui::Context) {
        if !self.show_voice {
            return;
        }
        egui::SidePanel::right("voice")
            .show_separator_line(false)
            .resizable(false)
            .exact_width(340.0)
            .frame(egui::Frame::none().fill(PANEL).inner_margin(egui::Margin::same(20.0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.voice_panel_ui(ui));
            });
    }

    fn voice_panel_ui(&mut self, ui: &mut egui::Ui) {
        let on = self.shared.voice_on.load(Ordering::Relaxed);
        let hook_ver = install::installed_hook_version();
        ui.horizontal(|ui| {
            ui.label(RichText::new("VOICE CHANGER").font(bold(11.0)).color(DIM));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("✕").size(15.0)).frame(false)).clicked() {
                    self.show_voice = false;
                }
            });
        });
        ui.label(RichText::new("Changes your real voice, live").font(bold(19.0)));
        ui.add_space(6.0);

        if self.hooked.is_none() {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Plug MoneyBoard into your mic first.").color(GOLD));
                if ui.button("Set up").clicked() {
                    self.show_setup = true;
                }
            });
            ui.add_space(6.0);
        } else if hook_ver < crate::proto::HOOK_VERSION {
            card_frame().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new("Your mic hook is from an older MoneyBoard. Reinstall it once to use the voice changer.").color(GOLD));
                let busy = self.hook_rx.is_some();
                if ui.add_enabled(!busy, egui::Button::new("Reinstall hook")).clicked() {
                    let ctx = ui.ctx().clone();
                    self.hook_selected(&ctx);
                }
            });
            ui.add_space(6.0);
        }

        // big on/off switch
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::click());
        let p = ui.painter();
        p.rect_filled(rect, Rounding::same(12.0), if on { BLUE } else if resp.hovered() { CARD_HI } else { CARD });
        let txt = if on { "●  ON — everyone hears it" } else { "Turn on" };
        p.text(rect.center(), Align2::CENTER_CENTER, txt, bold(16.0), if on { BG } else { TEXT });
        if resp.clicked() {
            self.shared.voice_on.store(!on, Ordering::Relaxed);
        }
        ui.label(RichText::new(format!("Hotkey: {}  (works in games)", hotkeys::pretty(&self.cfg.voice_hotkey))).size(12.0).color(DIM));

        theme::section(ui, "Voices");
        let cur = self.cfg.voice.clone();
        let w = (ui.available_width() - 16.0) / 3.0;
        for row in fx::voice_presets().chunks(3) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (icon, name, v) in row {
                    let sel = &cur == v;
                    let (r, resp) = ui.allocate_exact_size(vec2(w, 58.0), Sense::click());
                    let p = ui.painter();
                    p.rect_filled(r, Rounding::same(12.0), if sel { BLUE.gamma_multiply(0.22) } else if resp.hovered() { CARD_HI } else { CARD });
                    if sel {
                        p.rect_stroke(r, Rounding::same(12.0), Stroke::new(1.5, BLUE));
                    }
                    p.text(r.center() - vec2(0.0, 9.0), Align2::CENTER_CENTER, *icon, FontId::proportional(19.0), if sel { BLUE } else { TEXT });
                    p.text(r.center() + vec2(0.0, 15.0), Align2::CENTER_CENTER, *name, FontId::proportional(12.0), if sel { TEXT } else { DIM });
                    if resp.clicked() {
                        self.cfg.voice = v.clone();
                        self.shared.voice_on.store(true, Ordering::Relaxed);
                        self.dirty = true;
                    }
                }
            });
        }

        ui.add_space(4.0);
        egui::CollapsingHeader::new(RichText::new("Fine-tune").color(DIM)).default_open(true).show(ui, |ui| {
            let v = &mut self.cfg.voice;
            let mut ch = false;
            ch |= ui.add(egui::Slider::new(&mut v.pitch, -12.0..=12.0).step_by(0.5).text("pitch")).changed();
            ch |= ui.add(egui::Slider::new(&mut v.echo, 0.0..=1.0).text("echo")).changed();
            ch |= ui.add(egui::Slider::new(&mut v.gain, 0.0..=3.0).text("volume")).changed();
            ui.horizontal(|ui| {
                ch |= ui.checkbox(&mut v.robot, "Robot").changed();
                ch |= ui.checkbox(&mut v.loud, "Earrape").changed();
            });
            if ch {
                self.dirty = true;
            }
        });

        theme::section(ui, "On / off hotkey");
        let hk = self.cfg.voice_hotkey.clone();
        self.hotkey_button(ui, Capture::Voice, &hk);

        ui.add_space(14.0);
        ui.label(
            RichText::new("Works in every app that uses your mic. To hear yourself: turn it on, say something, then hit Clip it — the replay has your changed voice.")
                .size(12.0)
                .color(DIM),
        );
    }

    fn draw_pad(&self, ui: &egui::Ui, i: usize, rect: Rect, resp: &egui::Response, hovering_edit: bool, edit_rect: Rect) {
        let p = &self.pads[i];
        let id = p.cfg.id;
        let col = Color32::from_rgb(p.cfg.color[0], p.cfg.color[1], p.cfg.color[2]);
        let progress = self.shared.progress(id);
        let playing = progress.is_some();
        let selected = self.selected == Some(id);
        let painter = ui.painter();
        let bg = if resp.is_pointer_button_down_on() && !hovering_edit {
            CARD
        } else if resp.hovered() || selected {
            CARD_HI
        } else {
            CARD
        };
        painter.rect_filled(rect, Rounding::same(16.0), bg);
        if playing || selected {
            painter.rect_stroke(rect, Rounding::same(16.0), Stroke::new(1.5, if playing { col } else { col.gamma_multiply(0.6) }));
        }

        // top row: color dot + effect chip
        let mut x = rect.left() + 16.0;
        painter.circle_filled(pos2(x + 4.0, rect.top() + 22.0), 4.5, col);
        x += 16.0;
        if let Some(l) = p.cfg.fx.label() {
            let icon = fx::presets().into_iter().find(|q| q.1 == l).map(|q| q.0).unwrap_or("✨");
            let g = painter.layout_no_wrap(format!("{icon} {l}"), FontId::proportional(11.5), col);
            let r = Rect::from_min_size(pos2(x, rect.top() + 13.0), g.size() + vec2(12.0, 6.0));
            painter.rect_filled(r, Rounding::same(8.0), col.gamma_multiply(0.14));
            painter.galley(r.min + vec2(6.0, 3.0), g, col);
        }

        // play button
        let c = rect.right_top() + vec2(-28.0, 26.0);
        painter.circle_filled(c, 15.0, if playing { col } else { col.gamma_multiply(0.16) });
        painter.text(c + vec2(if playing { 0.0 } else { 1.0 }, 0.0), Align2::CENTER_CENTER, if playing { "⏹" } else { "▶" }, FontId::proportional(13.0), if playing { BG } else { col });

        // edit button (on hover)
        if resp.hovered() || selected {
            painter.circle_filled(edit_rect.center(), 13.0, if hovering_edit { LINE } else { CARD });
            painter.text(edit_rect.center(), Align2::CENTER_CENTER, "✎", FontId::proportional(13.0), if hovering_edit { TEXT } else { DIM });
        }

        // name
        let name_rect = Rect::from_min_size(rect.min + vec2(16.0, 46.0), vec2(rect.width() - 32.0, 44.0));
        let galley = painter.layout(p.cfg.name.clone(), bold(15.5), TEXT, name_rect.width());
        painter.with_clip_rect(name_rect).galley(name_rect.min, galley, TEXT);

        // footer
        let dur = p.data.as_ref().map(|d| d.len() as f32 / SR as f32).unwrap_or(0.0);
        painter.text(
            rect.left_bottom() + vec2(16.0, -16.0),
            Align2::LEFT_BOTTOM,
            if p.err { "file missing".to_string() } else { fmt_t(dur) },
            FontId::proportional(12.0),
            if p.err { RED } else { DIM },
        );
        let hk = if self.capture == Some(Capture::Pad(id)) { "press keys…".to_string() } else { hotkeys::pretty(&p.cfg.hotkey) };
        if !p.cfg.hotkey.is_empty() || self.capture == Some(Capture::Pad(id)) {
            let g = painter.layout_no_wrap(hk, FontId::proportional(11.5), GOLD);
            let r = Rect::from_min_size(rect.right_bottom() + vec2(-g.size().x - 28.0, -g.size().y - 20.0), g.size() + vec2(12.0, 6.0));
            painter.rect_filled(r, Rounding::same(7.0), BG);
            painter.galley(r.min + vec2(6.0, 3.0), g, GOLD);
        }

        // progress
        if let Some(pr) = progress {
            let bar = Rect::from_min_size(pos2(rect.left() + 16.0, rect.bottom() - 7.0), vec2((rect.width() - 32.0) * pr, 3.0));
            painter.rect_filled(bar, Rounding::same(2.0), col);
            ui.ctx().request_repaint();
        }
    }

    fn pick_files(&mut self) {
        if let Some(files) = rfd::FileDialog::new().add_filter("Audio", &["mp3", "wav", "ogg", "flac", "m4a", "aac"]).pick_files() {
            for f in files {
                self.import_file(&f);
            }
        }
    }

    // ------------------------------------------------------------ sound panel

    fn sound_panel(&mut self, ctx: &egui::Context) {
        let Some(id) = self.selected else { return };
        let Some(idx) = self.pad_idx(id) else {
            self.selected = None;
            return;
        };
        egui::SidePanel::right("sound").show_separator_line(false)
            .resizable(false)
            .exact_width(340.0)
            .frame(egui::Frame::none().fill(PANEL).inner_margin(egui::Margin::same(20.0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.sound_panel_ui(ui, idx));
            });
    }

    fn sound_panel_ui(&mut self, ui: &mut egui::Ui, idx: usize) {
        let id = self.pads[idx].cfg.id;
        let col = {
            let c = self.pads[idx].cfg.color;
            Color32::from_rgb(c[0], c[1], c[2])
        };
        let mut fx_changed = false;
        let mut delete = false;

        ui.horizontal(|ui| {
            ui.label(RichText::new("EDIT SOUND").font(bold(11.0)).color(DIM));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("✕").size(15.0)).frame(false)).clicked() {
                    self.selected = None;
                }
            });
        });
        let r = ui.add(egui::TextEdit::singleline(&mut self.pads[idx].cfg.name).font(bold(19.0)).frame(false).desired_width(f32::INFINITY));
        if r.changed() {
            self.dirty = true;
        }
        ui.add_space(6.0);

        // big play button with progress
        let progress = self.shared.progress(id);
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
        let p = ui.painter();
        p.rect_filled(rect, Rounding::same(12.0), if resp.hovered() { col.gamma_multiply(0.3) } else { col.gamma_multiply(0.2) });
        if let Some(pr) = progress {
            let mut f = rect;
            f.set_width(rect.width() * pr);
            p.rect_filled(f, Rounding::same(12.0), col.gamma_multiply(0.45));
            ui.ctx().request_repaint();
        }
        let dur = self.pads[idx].data.as_ref().map(|d| d.len() as f32 / SR as f32).unwrap_or(0.0);
        p.text(rect.center(), Align2::CENTER_CENTER, if progress.is_some() { "⏹  Stop".to_string() } else { format!("▶  Play   {}", fmt_t(dur)) }, bold(15.0), TEXT);
        if resp.clicked() {
            self.play_pad(id);
        }

        // effects
        theme::section(ui, "Effects");
        let presets = fx::presets();
        let cur = self.pads[idx].cfg.fx.clone();
        let w = (ui.available_width() - 16.0) / 3.0;
        for row in presets.chunks(3) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                for (icon, name, f) in row {
                    let on = &cur == f;
                    let (r, resp) = ui.allocate_exact_size(vec2(w, 58.0), Sense::click());
                    let p = ui.painter();
                    p.rect_filled(r, Rounding::same(12.0), if on { col.gamma_multiply(0.22) } else if resp.hovered() { CARD_HI } else { CARD });
                    if on {
                        p.rect_stroke(r, Rounding::same(12.0), Stroke::new(1.5, col));
                    }
                    p.text(r.center() - vec2(0.0, 9.0), Align2::CENTER_CENTER, *icon, FontId::proportional(19.0), if on { col } else { TEXT });
                    p.text(r.center() + vec2(0.0, 15.0), Align2::CENTER_CENTER, *name, FontId::proportional(12.0), if on { TEXT } else { DIM });
                    if resp.clicked() {
                        self.pads[idx].cfg.fx = f.clone();
                        fx_changed = true;
                    }
                }
            });
        }
        ui.add_space(4.0);
        egui::CollapsingHeader::new(RichText::new("Fine-tune").color(DIM)).default_open(!cur.is_plain() && cur.label() == Some("Custom")).show(ui, |ui| {
            let f = &mut self.pads[idx].cfg.fx;
            let mut ch = false;
            ch |= ui.add(egui::Slider::new(&mut f.pitch, -12.0..=12.0).step_by(0.5).text("pitch")).changed();
            ch |= ui.add(egui::Slider::new(&mut f.speed, 0.5..=2.0).step_by(0.05).text("speed")).changed();
            ch |= ui.add(egui::Slider::new(&mut f.echo, 0.0..=1.0).text("echo")).changed();
            ui.horizontal(|ui| {
                ch |= ui.checkbox(&mut f.reverse, "Reverse").changed();
                ch |= ui.checkbox(&mut f.robot, "Robot").changed();
                ch |= ui.checkbox(&mut f.loud, "Earrape").changed();
            });
            if ch {
                self.fx_pending = true;
            }
        });

        theme::section(ui, "Volume");
        if ui.add(egui::Slider::new(&mut self.pads[idx].cfg.volume, 0.0..=2.0).show_value(false)).changed() {
            self.dirty = true;
            self.sync_hotkeys();
        }

        if !self.cfg.folders.is_empty() {
            theme::section(ui, "Folder");
            let cur = self.pads[idx].cfg.folder.clone();
            egui::ComboBox::from_id_salt("pad-folder")
                .width(ui.available_width() - 4.0)
                .selected_text(if cur.is_empty() { "No folder".to_string() } else { cur.clone() })
                .show_ui(ui, |ui| {
                    let mut opts = vec![String::new()];
                    opts.extend(self.cfg.folders.iter().cloned());
                    for f in opts {
                        let label = if f.is_empty() { "No folder".to_string() } else { f.clone() };
                        if ui.selectable_label(cur == f, label).clicked() {
                            self.pads[idx].cfg.folder = f;
                            self.dirty = true;
                        }
                    }
                });
        }

        theme::section(ui, "Hotkey");
        ui.horizontal(|ui| {
            let hk = self.pads[idx].cfg.hotkey.clone();
            self.hotkey_button(ui, Capture::Pad(id), &hk);
            if !hk.is_empty() && ui.add(egui::Button::new("✕").frame(false)).on_hover_text("Remove hotkey").clicked() {
                self.pads[idx].cfg.hotkey.clear();
                self.sync_hotkeys();
                self.dirty = true;
            }
        });

        theme::section(ui, "Color");
        ui.horizontal(|ui| {
            for c in PAD_COLORS {
                let (r, re) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                let cc = Color32::from_rgb(c[0], c[1], c[2]);
                ui.painter().circle_filled(r.center(), 9.0, cc);
                if self.pads[idx].cfg.color == c {
                    ui.painter().circle_stroke(r.center(), 11.5, Stroke::new(1.5, TEXT));
                }
                if re.clicked() {
                    self.pads[idx].cfg.color = c;
                    self.dirty = true;
                }
            }
        });

        ui.add_space(18.0);
        if ui.add(egui::Button::new(RichText::new("🗑  Delete sound").color(RED)).frame(false)).clicked() {
            delete = true;
        }

        if fx_changed {
            self.fx_pending = true;
        }
        if self.fx_pending && !ui.input(|i| i.pointer.any_down()) {
            self.fx_pending = false;
            self.shared.stop_tag(id);
            self.pads[idx].rerender();
            self.sync_hotkeys();
            self.dirty = true;
        }
        if delete {
            self.shared.stop_tag(id);
            self.deleted_files.insert(self.pads[idx].cfg.file.to_lowercase());
            self.pads.remove(idx);
            self.selected = None;
            self.sync_hotkeys();
            self.dirty = true;
        }
    }

    fn hotkey_button(&mut self, ui: &mut egui::Ui, target: Capture, current: &str) {
        let listening = self.capture == Some(target);
        let text = if listening {
            "Press a key combo…".to_string()
        } else if current.is_empty() {
            "Set hotkey".to_string()
        } else {
            hotkeys::pretty(current)
        };
        let b = egui::Button::new(RichText::new(text).color(if listening { GOLD } else { TEXT })).fill(CARD_HI).stroke(Stroke::new(1.0, if listening { GOLD } else { CARD_HI }));
        if ui.add(b).on_hover_text("Works everywhere, even in games. Esc cancels.").clicked() {
            self.capture = Some(target);
        }
    }

    // ------------------------------------------------------------ modals

    fn setup_window(&mut self, ctx: &egui::Context) {
        if !self.show_setup || self.hooked.is_some() {
            self.show_setup = false;
            return;
        }
        theme::backdrop(ctx);
        let busy = self.hook_rx.is_some();
        egui::Window::new("setup")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(440.0).max_width(440.0)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    ui.label(RichText::new("🎤").size(40.0));
                    ui.label(RichText::new("Plug MoneyBoard into your mic").font(bold(22.0)));
                    ui.add_space(4.0);
                    ui.label(RichText::new("Your sounds come out of your real microphone, so any app or game that uses it hears them. No extra devices, nothing to set up anywhere else.").color(DIM));
                    ui.add_space(10.0);
                    let name = self.selected_mic().map(|m| m.name).unwrap_or_else(|| "No microphone found".into());
                    ui.label(RichText::new(format!("Mic: {name}")).font(bold(14.0)));
                    ui.add_space(10.0);
                    let label = if busy { "Plugging in… check the Windows prompt" } else { "Plug it in" };
                    let b = egui::Button::new(RichText::new(label).font(bold(15.5)).color(ON_ACCENT)).fill(GREEN).rounding(Rounding::same(12.0)).min_size(vec2(260.0, 44.0));
                    if ui.add_enabled(!busy && self.selected_mic().is_some(), b).clicked() {
                        self.hook_selected(ctx);
                    }
                    ui.add_space(2.0);
                    ui.label(RichText::new("Windows asks for permission once. Your audio blips for a second.").size(12.0).color(FAINT));
                    ui.add_space(4.0);
                    if ui.add(egui::Button::new(RichText::new("Not now").color(DIM)).frame(false)).clicked() {
                        self.show_setup = false;
                    }
                });
            });
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        theme::backdrop(ctx);
        let mut open = true;
        let busy = self.hook_rx.is_some();
        let live = self.shared.apo.lock().live();
        let settings_h = (ctx.screen_rect().height() - 90.0).clamp(300.0, 760.0);
        egui::Window::new("settings")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(500.0).max_width(500.0).min_height(settings_h).max_height(settings_h)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Settings").font(bold(22.0)));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(egui::Button::new(RichText::new("✕").size(16.0)).frame(false)).clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            open = false;
                        }
                    });
                });
                egui::ScrollArea::vertical().auto_shrink([false, false]).max_height(settings_h - 60.0).show(ui, |ui| {
                    let mut rebuild = false;
                    let mut live_change = false;

                    theme::section(ui, "Microphone");
                    let names: Vec<String> = self.mics.iter().map(|m| m.name.clone()).collect();
                    let def = self.default_mic.as_ref().and_then(|g| self.mics.iter().find(|m| &m.guid == g)).map(|m| format!("Default ({})", m.name)).unwrap_or_else(|| "Default".into());
                    let shown = if self.cfg.mic.is_empty() { def.clone() } else { self.cfg.mic.clone() };
                    egui::ComboBox::from_id_salt("mic").width(ui.available_width() - 4.0).selected_text(shown).show_ui(ui, |ui| {
                        if ui.selectable_label(self.cfg.mic.is_empty(), &def).clicked() {
                            self.cfg.mic.clear();
                            rebuild = true;
                        }
                        for n in &names {
                            if ui.selectable_label(&self.cfg.mic == n, n).clicked() {
                                self.cfg.mic = n.clone();
                                rebuild = true;
                            }
                        }
                    });
                    let mic = self.selected_mic();
                    let here = mic.as_ref().map(|m| Some(&m.guid) == self.hooked.as_ref()).unwrap_or(false);
                    card_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let (t, c) = if here && live {
                            ("Live — anything using this mic hears your sounds", GREEN)
                        } else if here {
                            ("Plugged in — goes live when an app uses this mic", BLUE)
                        } else if self.hooked.is_some() {
                            ("Plugged into a different mic", GOLD)
                        } else {
                            ("Not plugged in yet", GOLD)
                        };
                        ui.label(RichText::new(format!("● {t}")).color(c));
                        ui.horizontal(|ui| {
                            let main = if here { "Reinstall" } else { "Plug into this mic" };
                            if ui.add_enabled(!busy, egui::Button::new(main)).clicked() {
                                self.hook_selected(ctx);
                            }
                            if here && !live {
                                let next = match install::hook_mode().as_deref() {
                                    Some("efx") => "sfx",
                                    Some("sfx") => "gfx",
                                    _ => "efx",
                                };
                                if ui
                                    .add_enabled(!busy, egui::Button::new("Try another way"))
                                    .on_hover_text("Some mics only accept the hook in a different spot. Each click tries the next one.")
                                    .clicked()
                                {
                                    if let Some(m) = &mic {
                                        self.start_hook(ctx, format!("--hook {} {next}", m.guid));
                                    }
                                }
                            }
                            if self.hooked.is_some() && ui.add_enabled(!busy, egui::Button::new(RichText::new("Unplug").color(DIM)).frame(false)).clicked() {
                                self.start_hook(ctx, "--unhook".into());
                            }
                            if busy {
                                ui.spinner();
                            }
                        });
                        if !live {
                            ui.add_space(4.0);
                            ui.label(RichText::new("Stuck on Ready? Copy this and send it to whoever helps you:").size(12.0).color(DIM));
                            if ui.button("📋  Copy diagnostics").clicked() {
                                let report = install::diagnostics(mic.as_ref(), live);
                                ui.output_mut(|o| o.copied_text = report);
                                self.toast("Diagnostics copied — paste it anywhere");
                            }
                        }
                    });

                    theme::section(ui, "Volume");
                    live_change |= ui.add(egui::Slider::new(&mut self.cfg.board_vol, 0.0..=2.0).text("how loud others hear sounds")).changed();
                    self.dirty |= ui
                        .checkbox(&mut self.cfg.play_all_limiter, "Limiter on 😈 Play all")
                        .on_hover_text("Off = every sound at full volume, hard clipping. Very loud.")
                        .changed();
                    rebuild |= ui.checkbox(&mut self.cfg.monitor_enabled, "Hear sounds myself").changed();
                    if self.cfg.monitor_enabled {
                        live_change |= ui.add(egui::Slider::new(&mut self.cfg.monitor_vol, 0.0..=2.0).text("my volume")).changed();
                    }

                    theme::section(ui, "Instant replay");
                    live_change |= ui.add(egui::Slider::new(&mut self.cfg.buffer_secs, 5..=audio::MAX_BUFFER_SECS).text("seconds kept").logarithmic(true)).changed();
                    rebuild |= ui.checkbox(&mut self.cfg.capture_desktop, "Also record what I hear (other people, games)").changed();
                    ui.horizontal(|ui| {
                        live_change |= ui.checkbox(&mut self.cfg.clip_mic, "Include my mic in clips").changed();
                        live_change |= ui.checkbox(&mut self.cfg.clip_desktop, "Include what I hear").changed();
                    });

                    theme::section(ui, "Live captions");
                    live_change |= ui.checkbox(&mut self.cfg.live_captions, "Transcribe in the background (clips open instantly)").changed();
                    let models = [("tiny.en", "Fastest"), ("base.en", "Balanced"), ("small.en", "Most accurate (slower)"), ("base", "Any language"), ("small", "Any language, accurate")];
                    let curm = models.iter().find(|m| m.0 == self.cfg.model).map(|m| m.1).unwrap_or("?");
                    egui::ComboBox::from_id_salt("model").width(ui.available_width() - 4.0).selected_text(format!("Speech model: {curm}")).show_ui(ui, |ui| {
                        for (k, label) in models {
                            if ui.selectable_label(self.cfg.model == k, label).clicked() {
                                self.cfg.model = k.into();
                                live_change = true;
                            }
                        }
                    });
                    if !transcribe::model_path(&self.cfg.model).exists() {
                        ui.label(RichText::new("Downloads once, the first time it's needed.").size(12.0).color(DIM));
                    }
                    if !self.live_status.is_empty() {
                        ui.label(RichText::new(&self.live_status).size(12.0).color(GOLD));
                    }

                    theme::section(ui, "Hotkeys");
                    egui::Grid::new("hk").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
                        ui.label("Clip it");
                        let c = self.cfg.clip_hotkey.clone();
                        self.hotkey_button(ui, Capture::Clip, &c);
                        ui.end_row();
                        ui.label("Stop all sounds");
                        let s = self.cfg.stop_hotkey.clone();
                        self.hotkey_button(ui, Capture::Stop, &s);
                        ui.end_row();
                        ui.label("Voice changer on/off");
                        let v = self.cfg.voice_hotkey.clone();
                        self.hotkey_button(ui, Capture::Voice, &v);
                        ui.end_row();
                    });

                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("📁  Sounds folder").clicked() {
                            let _ = std::process::Command::new("explorer").arg(crate::sounds_dir()).spawn();
                        }
                        if ui.button("⟳  Refresh mics").clicked() {
                            let (m, d) = install::list_mics();
                            self.mics = m;
                            self.default_mic = d;
                            rebuild = true;
                        }
                    });
                    for e in self.stream_errs.iter().chain(self.hotkey_errs.iter()) {
                        ui.label(RichText::new(format!("⚠ {e}")).size(12.0).color(RED));
                    }

                    if live_change {
                        self.apply_live();
                        self.dirty = true;
                    }
                    if rebuild {
                        self.apply_live();
                        self.rebuild_streams();
                        self.dirty = true;
                    }
                });
            });
        if !open {
            self.show_settings = false;
        }
    }

    fn clip_window(&mut self, ctx: &egui::Context) {
        let Some(cid) = self.open_clip else { return };
        let Some(idx) = self.clips.iter().position(|c| c.id == cid) else {
            self.open_clip = None;
            return;
        };
        theme::backdrop(ctx);
        let width = (ctx.screen_rect().width() - 80.0).min(1060.0);
        let shared = self.shared.clone();
        let mut act = EditorAction::None;
        let mut switch: Option<u64> = None;
        egui::Window::new("clip")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .min_width(width).max_width(width)
            .show(ctx, |ui| {
                if self.clips.len() > 1 {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("RECENT").font(bold(11.0)).color(DIM));
                        for c in &self.clips {
                            let txt = match &c.words {
                                Some(w) if !w.is_empty() => {
                                    let s: Vec<&str> = w.iter().rev().take(4).map(|w| w.text.as_str()).collect::<Vec<_>>().into_iter().rev().collect();
                                    format!("…{}", s.join(" "))
                                }
                                _ => format!("Clip {}", c.id),
                            };
                            if ui.selectable_label(c.id == cid, truncate(&txt, 26)).clicked() {
                                switch = Some(c.id);
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
                act = self.clips[idx].ui(ui, &shared);
            });
        if let Some(s) = switch {
            shared.stop_tag(TAG_PREVIEW);
            self.open_clip = Some(s);
        }
        match act {
            EditorAction::None => {}
            EditorAction::Close => {
                shared.stop_tag(TAG_PREVIEW);
                self.open_clip = None;
            }
            EditorAction::Retranscribe => {
                self.clips[idx].reset_words();
                let c = &self.clips[idx];
                self.send_full(c);
            }
            EditorAction::AddToBoard { samples, name } => {
                let path = unique_path(&crate::sounds_dir(), &sanitize(&name), "wav");
                match audio::save_wav(&path, &samples) {
                    Ok(()) => {
                        shared.stop_tag(TAG_PREVIEW);
                        let id = self.add_pad(name.clone(), path, samples);
                        self.open_clip = None;
                        self.selected = Some(id);
                        self.toast(format!("“{name}” added. Try an effect →"));
                    }
                    Err(e) => self.toast(format!("Couldn't save: {e:#}")),
                }
            }
        }
    }

    fn toast_ui(&mut self, ctx: &egui::Context) {
        let Some((t, at)) = &self.toast else { return };
        let age = at.elapsed().as_secs_f32();
        if age > 4.5 {
            self.toast = None;
            return;
        }
        let alpha = (4.5 - age).clamp(0.0, 0.5) * 2.0;
        egui::Area::new(egui::Id::new("toast")).order(egui::Order::Tooltip).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -28.0)).interactable(false).show(ctx, |ui| {
            egui::Frame::none().fill(CARD_HI.gamma_multiply(alpha)).rounding(Rounding::same(20.0)).inner_margin(egui::Margin::symmetric(18.0, 10.0)).show(ui, |ui| {
                ui.label(RichText::new(t.as_str()).color(TEXT.gamma_multiply(alpha)));
            });
        });
        ctx.request_repaint();
    }

    fn handle_capture(&mut self, ctx: &egui::Context) {
        let Some(target) = self.capture else { return };
        let mut result: Option<Option<String>> = None;
        ctx.input(|i| {
            for e in &i.events {
                if let egui::Event::Key { key, pressed: true, modifiers, .. } = e {
                    if *key == egui::Key::Escape {
                        result = Some(None);
                    } else if *key == egui::Key::Backspace || *key == egui::Key::Delete {
                        result = Some(Some(String::new()));
                    } else if let Some(s) = hotkeys::combo_string(*key, *modifiers) {
                        result = Some(Some(s));
                    }
                }
            }
        });
        if let Some(r) = result {
            self.capture = None;
            if let Some(s) = r {
                match target {
                    Capture::Clip => self.cfg.clip_hotkey = s,
                    Capture::Stop => self.cfg.stop_hotkey = s,
                    Capture::Voice => self.cfg.voice_hotkey = s,
                    Capture::Pad(id) => {
                        if let Some(p) = self.pads.iter_mut().find(|p| p.cfg.id == id) {
                            p.cfg.hotkey = s;
                        }
                    }
                }
                self.sync_hotkeys();
                self.dirty = true;
            }
        }
    }

    fn poll_online(&mut self) {
        while let Ok(r) = self.online.rx.try_recv() {
            match r {
                online::Resp::List { feed, page, res } => {
                    if feed != self.feed || page != self.online_page {
                        continue; // an older request; user moved on
                    }
                    self.online_busy = false;
                    match res {
                        Ok(items) => {
                            self.online_more = items.len() >= 20;
                            let have: std::collections::HashSet<String> = self.online_items.iter().map(|i| i.url.clone()).collect();
                            self.online_items.extend(items.into_iter().filter(|i| !have.contains(&i.url)));
                        }
                        Err(e) => self.online_err = Some(e),
                    }
                }
                online::Resp::Sound { url, then, res } => {
                    self.online_loading.remove(&url);
                    match res {
                        Ok(l) => {
                            if self.online_cache.len() > 80 {
                                self.online_cache.clear(); // keep memory small
                            }
                            self.online_cache.insert(url.clone(), l.clone());
                            let name = self.online_items.iter().find(|i| i.url == url).map(|i| i.name.clone()).unwrap_or_else(|| "Sound".into());
                            self.online_do(url, name, then, l);
                        }
                        Err(e) => self.toast(format!("⚠ {e}")),
                    }
                }
            }
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        self.poll_online();
        let von = self.shared.voice_on.load(Ordering::Relaxed);
        self.shared.apo.lock().set_voice(von, &self.cfg.voice);
        // clips grabbed by the global hotkey (maybe while in a game)
        let pend: Vec<_> = std::mem::take(&mut *self.pending.lock());
        if !pend.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
            for (m, d, e) in pend {
                self.take_clip(m, d, e);
            }
            self.toast("✂ Clipped! Cut it when you're ready.");
        }
        while let Ok(msg) = self.tr.rx.try_recv() {
            match msg {
                Msg::Status(s) => {
                    if s.starts_with("Live captions") {
                        self.live_status = s;
                    } else {
                        for c in self.clips.iter_mut().filter(|c| c.words.is_none()) {
                            c.status = s.clone();
                        }
                    }
                }
                Msg::Done { clip_id, words, append } => {
                    self.live_status.clear();
                    if let Some(c) = self.clips.iter_mut().find(|c| c.id == clip_id) {
                        if append {
                            c.append_words(words);
                        } else {
                            c.words = Some(words);
                        }
                    }
                }
                Msg::Failed { clip_id, err } => {
                    if let Some(c) = self.clips.iter_mut().find(|c| c.id == clip_id) {
                        c.words.get_or_insert_with(Vec::new);
                        c.tail_pending = false;
                        c.status = err.clone();
                    }
                    self.toast(format!("Transcription failed: {err}"));
                }
            }
        }
        let dl = self.tr.download_progress.load(Ordering::Relaxed);
        if dl > 0 && dl < 1000 {
            for c in self.clips.iter_mut().filter(|c| c.words.is_none()) {
                c.status = format!("Downloading speech model… {:.0}%", dl as f32 / 10.0);
            }
        }
        if let Some(rx) = &self.hook_rx {
            if let Ok(r) = rx.try_recv() {
                self.hook_rx = None;
                self.hooked = install::hooked_mic();
                let (m, d) = install::list_mics();
                self.mics = m;
                self.default_mic = d;
                self.rebuild_streams();
                match r {
                    Ok(()) if self.hooked.is_some() => {
                        self.show_setup = false;
                        self.toast("🎤 Plugged in! Your sounds now come through your mic.");
                    }
                    Ok(()) => self.toast("Unplugged — your mic is back to normal."),
                    Err(e) => self.toast(format!("Didn't work: {e}")),
                }
            }
        }
        if self.last_hook_check.elapsed().as_secs() >= 3 {
            self.last_hook_check = Instant::now();
            self.hooked = install::hooked_mic();
            self.adopt_external();
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        for f in dropped {
            self.import_file(&f);
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);
        self.handle_capture(ctx);
        self.header(ctx);
        self.replay_strip(ctx);
        self.sound_panel(ctx);
        self.voice_panel(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG).inner_margin(egui::Margin { left: 22.0, right: 22.0, top: 14.0, bottom: 10.0 }))
            .show(ctx, |ui| self.board(ui));
        self.clip_window(ctx);
        self.settings_window(ctx);
        self.setup_window(ctx);
        self.toast_ui(ctx);
        // ~15 fps for the live waveform; nearly idle when minimized
        let minimized = ctx.input(|i| i.viewport().minimized).unwrap_or(false);
        ctx.request_repaint_after(std::time::Duration::from_millis(if minimized { 1000 } else { 66 }));
        if self.dirty {
            self.save();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save();
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        s.chars().take(n - 1).collect::<String>() + "…"
    } else {
        s.to_string()
    }
}

fn sanitize(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '_' }).collect();
    let t = t.trim().to_string();
    if t.is_empty() {
        "sound".into()
    } else {
        t.chars().take(48).collect()
    }
}

fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut p = dir.join(format!("{stem}.{ext}"));
    let mut i = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({i}).{ext}"));
        i += 1;
    }
    p
}
