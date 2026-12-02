//! Clip editor: waveform + transcript, drag to select, click words to cut.

use crate::audio::{Shared, SR, TAG_PREVIEW};
use crate::theme::*;
use crate::transcribe::Word;
use egui::{pos2, vec2, Align2, Color32, FontId, Pos2, Rect, Rounding, Sense, Stroke};
use std::sync::atomic::Ordering;
use std::sync::Arc;

const BLOCK: usize = 256;

pub struct Clip {
    pub id: u64,
    pub label: String,
    pub mic: Arc<Vec<f32>>,
    pub desk: Arc<Vec<f32>>,
    pub use_mic: bool,
    pub use_desk: bool,
    pub mix: Arc<Vec<f32>>,
    blocks: Vec<(f32, f32)>,
    pub words: Option<Vec<Word>>,
    pub tail_pending: bool,
    pub status: String,
    pub sel: (f32, f32),
    view: (f32, f32),
    drag: Drag,
    pub name: String,
    name_touched: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    New(f32),
    Left,
    Right,
    Move(f32),
}

pub enum EditorAction {
    None,
    AddToBoard { samples: Vec<f32>, name: String },
    Retranscribe,
    Close,
}

impl Clip {
    pub fn new(id: u64, label: String, mic: Vec<f32>, desk: Vec<f32>, use_mic: bool, use_desk: bool) -> Self {
        let mut c = Self {
            id,
            label,
            mic: Arc::new(mic),
            desk: Arc::new(desk),
            use_mic,
            use_desk,
            mix: Arc::new(Vec::new()),
            blocks: Vec::new(),
            words: None,
            tail_pending: false,
            status: "Transcribing…".into(),
            sel: (0.0, 0.0),
            view: (0.0, 1.0),
            drag: Drag::None,
            name: String::new(),
            name_touched: false,
        };
        c.remix();
        let d = c.dur();
        c.view = (0.0, d);
        c.sel = ((d - 3.0).max(0.0), d);
        c
    }

    pub fn dur(&self) -> f32 {
        self.mix.len() as f32 / SR as f32
    }

    pub fn remix(&mut self) {
        let n = self.mic.len().max(self.desk.len());
        let mut m = vec![0.0f32; n];
        if self.use_mic {
            for (o, &x) in m.iter_mut().zip(self.mic.iter()) {
                *o += x;
            }
        }
        if self.use_desk {
            for (o, &x) in m.iter_mut().zip(self.desk.iter()) {
                *o += x;
            }
        }
        m.iter_mut().for_each(|x| *x = x.clamp(-1.0, 1.0));
        self.blocks = m
            .chunks(BLOCK)
            .map(|c| c.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &x| (lo.min(x), hi.max(x))))
            .collect();
        self.mix = Arc::new(m);
    }

    fn sel_samples(&self) -> (usize, usize) {
        let a = (self.sel.0.min(self.sel.1).max(0.0) * SR as f32) as usize;
        let b = (self.sel.0.max(self.sel.1) * SR as f32) as usize;
        (a.min(self.mix.len()), b.min(self.mix.len()))
    }

    fn selected_text(&self) -> String {
        let Some(words) = &self.words else { return String::new() };
        let (a, b) = (self.sel.0.min(self.sel.1), self.sel.0.max(self.sel.1));
        let t: Vec<&str> = words
            .iter()
            .filter(|w| {
                let mid = (w.start + w.end) / 2.0;
                mid >= a && mid <= b
            })
            .map(|w| w.text.as_str())
            .collect();
        let s = t.join(" ");
        let s = s.trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace()).to_string();
        if s.chars().count() > 40 {
            s.chars().take(40).collect::<String>() + "…"
        } else {
            s
        }
    }

    fn select_word(&mut self, i: usize, extend: bool) {
        let Some(words) = &self.words else { return };
        let w = &words[i];
        let (s, e) = ((w.start - 0.04).max(0.0), (w.end + 0.06).min(self.dur()));
        if extend {
            let a = self.sel.0.min(self.sel.1).min(s);
            let b = self.sel.0.max(self.sel.1).max(e);
            self.sel = (a, b);
        } else {
            self.sel = (s, e);
        }
        if !self.name_touched {
            self.name = self.selected_text();
        }
    }

    /// Draws the editor; returns what the app should do.
    pub fn ui(&mut self, ui: &mut egui::Ui, shared: &Shared) -> EditorAction {
        let mut action = EditorAction::None;
        let dur = self.dur().max(0.01);

        // ---------- header row
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Cut your clip").font(bold(22.0)));
            ui.label(egui::RichText::new(&self.label).color(DIM));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(egui::RichText::new("✕").size(16.0)).frame(false)).on_hover_text("Close (Esc)").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    action = EditorAction::Close;
                }
                ui.add_space(8.0);
                let mut changed = false;
                changed |= ui.checkbox(&mut self.use_desk, "PC audio").changed();
                changed |= ui.checkbox(&mut self.use_mic, "My mic").changed();
                if changed {
                    self.remix();
                    action = EditorAction::Retranscribe;
                }
            });
        });

        // ---------- waveform
        let h = 190.0;
        let lane_h = 30.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h + lane_h + 18.0), Sense::click_and_drag());
        let ruler = Rect::from_min_size(rect.min, vec2(rect.width(), 18.0));
        let wave = Rect::from_min_size(pos2(rect.left(), ruler.bottom()), vec2(rect.width(), h));
        let lane = Rect::from_min_size(pos2(rect.left(), wave.bottom()), vec2(rect.width(), lane_h));
        // zoom / pan
        if resp.hovered() {
            let span = (self.view.1 - self.view.0).max(0.05);
            let (scroll, shift) = ui.input(|i| (i.smooth_scroll_delta, i.modifiers.shift));
            if let Some(p) = resp.hover_pos() {
                if scroll.y != 0.0 && !shift {
                    let f = (1.0 - scroll.y * 0.003).clamp(0.5, 2.0);
                    let at = (self.view.0 + (p.x - wave.left()) / wave.width() * span).clamp(0.0, dur);
                    let ns = (span * f).clamp(0.3, dur);
                    let r = (at - self.view.0) / span;
                    let mut a = at - r * ns;
                    a = a.clamp(0.0, (dur - ns).max(0.0));
                    self.view = (a, a + ns);
                }
                let pan = if shift { scroll.y } else { scroll.x };
                if pan != 0.0 {
                    let d = -pan / wave.width() * span;
                    let a = (self.view.0 + d).clamp(0.0, (dur - span).max(0.0));
                    self.view = (a, a + span);
                }
            }
        }
        let span = (self.view.1 - self.view.0).max(0.05);
        let v0 = self.view.0;
        let t2x = move |t: f32| wave.left() + (t - v0) / span * wave.width();
        let x2t = move |x: f32| (v0 + (x - wave.left()) / wave.width() * span).clamp(0.0, dur);

        // interaction
        let sx0 = t2x(self.sel.0.min(self.sel.1));
        let sx1 = t2x(self.sel.0.max(self.sel.1));
        const GRAB: f32 = 12.0;
        if let Some(p) = resp.hover_pos() {
            if (p.x - sx0).abs() < GRAB || (p.x - sx1).abs() < GRAB {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
        }
        if resp.drag_started() {
            // decide from where the mouse was *pressed*: a drag only registers after
            // moving a few pixels, by which point the pointer has left the handle
            let origin = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
            if let Some(p) = origin {
                let t = x2t(p.x);
                let (d0, d1) = ((p.x - sx0).abs(), (p.x - sx1).abs());
                self.drag = if d0.min(d1) < GRAB {
                    self.sel = (self.sel.0.min(self.sel.1), self.sel.0.max(self.sel.1));
                    if d0 < d1 || (d0 == d1 && p.x < sx0) {
                        Drag::Left
                    } else {
                        Drag::Right
                    }
                } else if p.x > sx0 && p.x < sx1 && ui.input(|i| i.modifiers.alt) {
                    Drag::Move(t - self.sel.0.min(self.sel.1))
                } else {
                    Drag::New(t)
                };
            }
        }
        if resp.dragged() {
            if let Some(p) = resp.interact_pointer_pos() {
                let t = x2t(p.x);
                match self.drag {
                    Drag::New(a) => self.sel = (a.min(t), a.max(t)),
                    Drag::Left => self.sel.0 = t.min(self.sel.1),
                    Drag::Right => self.sel.1 = t.max(self.sel.0),
                    Drag::Move(off) => {
                        let len = self.sel.1 - self.sel.0;
                        let a = (t - off).clamp(0.0, dur - len);
                        self.sel = (a, a + len);
                    }
                    Drag::None => {}
                }
                if !self.name_touched {
                    self.name = self.selected_text();
                }
            }
        }
        if resp.drag_stopped() {
            self.drag = Drag::None;
        }
        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let shift = ui.input(|i| i.modifiers.shift);
                if lane.contains(p) {
                    let t = x2t(p.x);
                    let hit = self.words.as_ref().and_then(|ws| ws.iter().position(|w| t >= w.start && t <= w.end));
                    if let Some(i) = hit {
                        self.select_word(i, shift);
                    }
                } else if !shift {
                    // click = preview from here
                    let s = (x2t(p.x) * SR as f32) as usize;
                    shared.play_range(TAG_PREVIEW, self.mix.clone(), s, self.mix.len(), 1.0, false, true);
                }
            }
        }

        // ---------- paint
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, Rounding::same(12.0), Color32::from_rgb(13, 15, 18));
        // ruler ticks
        let step = nice_step(span / (wave.width() / 80.0));
        let mut t = (self.view.0 / step).ceil() * step;
        while t <= self.view.1 {
            let x = t2x(t);
            painter.line_segment([pos2(x, ruler.bottom() - 5.0), pos2(x, wave.bottom())], Stroke::new(1.0, Color32::from_rgb(24, 30, 27)));
            painter.text(pos2(x + 3.0, ruler.top() + 2.0), Align2::LEFT_TOP, fmt_t(t), FontId::proportional(10.5), DIM);
            t += step;
        }
        // selection background
        let sel_rect = Rect::from_x_y_ranges(sx0.max(wave.left())..=sx1.min(wave.right()), wave.top()..=lane.bottom());
        if sx1 > wave.left() && sx0 < wave.right() {
            painter.rect_filled(sel_rect, Rounding::ZERO, Color32::from_rgba_unmultiplied(61, 220, 132, 26));
        }
        // waveform
        let mid = wave.center().y;
        let amp = wave.height() * 0.46;
        let w = wave.width().max(1.0) as usize;
        let spp = span * SR as f32 / w as f32; // samples per pixel
        for px in 0..w {
            let t0 = self.view.0 + px as f32 / w as f32 * span;
            let s0 = (t0 * SR as f32) as usize;
            let s1 = (s0 + spp.max(1.0) as usize).min(self.mix.len());
            if s0 >= self.mix.len() {
                break;
            }
            let (lo, hi) = if spp >= BLOCK as f32 * 2.0 {
                let b0 = s0 / BLOCK;
                let b1 = (s1 / BLOCK).max(b0 + 1).min(self.blocks.len());
                self.blocks[b0..b1].iter().fold((0.0f32, 0.0f32), |(l, h), &(a, b)| (l.min(a), h.max(b)))
            } else {
                self.mix[s0..s1.max(s0 + 1).min(self.mix.len())].iter().fold((0.0f32, 0.0f32), |(l, h), &x| (l.min(x), h.max(x)))
            };
            let x = wave.left() + px as f32 + 0.5;
            let inside = x >= sx0 && x <= sx1;
            let c = if inside { GREEN } else { Color32::from_rgb(52, 92, 72) };
            let y0 = mid - hi.max(0.004) * amp;
            let y1 = mid - lo.min(-0.004) * amp;
            painter.line_segment([pos2(x, y0), pos2(x, y1)], Stroke::new(1.0, c));
        }
        painter.line_segment([pos2(wave.left(), mid), pos2(wave.right(), mid)], Stroke::new(1.0, Color32::from_rgb(30, 40, 35)));
        // selection edges
        for x in [sx0, sx1] {
            if x >= wave.left() && x <= wave.right() {
                painter.line_segment([pos2(x, wave.top()), pos2(x, lane.bottom())], Stroke::new(2.0, GREEN));
                painter.rect_filled(Rect::from_center_size(pos2(x, wave.top() + 8.0), vec2(8.0, 16.0)), Rounding::same(3.0), GREEN);
            }
        }
        // word lane
        painter.rect_filled(lane, Rounding::ZERO, Color32::from_rgb(15, 19, 17));
        if let Some(words) = &self.words {
            let hover = resp.hover_pos();
            for wd in words {
                let x0 = t2x(wd.start);
                let x1 = t2x(wd.end);
                if x1 < lane.left() || x0 > lane.right() {
                    continue;
                }
                let r = Rect::from_x_y_ranges(x0 + 1.0..=(x1 - 1.0).max(x0 + 3.0), lane.top() + 4.0..=lane.bottom() - 4.0);
                let midt = (wd.start + wd.end) / 2.0;
                let selected = midt >= self.sel.0.min(self.sel.1) && midt <= self.sel.0.max(self.sel.1);
                let hovered = hover.map(|p| r.contains(p)).unwrap_or(false);
                let fill = if selected {
                    GREEN_DARK
                } else if hovered {
                    CARD_HI
                } else {
                    CARD
                };
                painter.rect_filled(r, Rounding::same(4.0), fill);
                let galley = painter.layout_no_wrap(wd.text.clone(), FontId::proportional(12.0), if selected { TEXT } else { DIM });
                if galley.size().x < r.width() - 4.0 {
                    painter.galley(pos2(r.center().x - galley.size().x / 2.0, r.center().y - galley.size().y / 2.0), galley, TEXT);
                }
            }
        }
        // preview playhead
        if shared.is_playing(TAG_PREVIEW) {
            let pos = f64::from_bits(shared.preview_pos.load(Ordering::Relaxed)) as f32 / SR as f32;
            let x = t2x(pos);
            if x >= wave.left() && x <= wave.right() {
                painter.line_segment([pos2(x, wave.top()), pos2(x, lane.bottom())], Stroke::new(1.5, GOLD));
            }
            ui.ctx().request_repaint();
        }
        // minimap when zoomed
        if span < dur - 0.01 {
            let bar = Rect::from_min_size(pos2(rect.left(), rect.bottom() - 3.0), vec2(rect.width(), 3.0));
            let a = bar.left() + self.view.0 / dur * bar.width();
            let b = bar.left() + self.view.1 / dur * bar.width();
            painter.rect_filled(Rect::from_x_y_ranges(a..=b, bar.y_range()), Rounding::same(2.0), DIM);
        }

        ui.label(
            egui::RichText::new("Click words to grab them (Shift+click for more)  ·  drag to select  ·  drag the edges to trim  ·  scroll to zoom")
                .size(12.0)
                .color(DIM),
        );

        // ---------- transcript
        ui.add_space(4.0);
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            match &self.words {
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(egui::RichText::new(&self.status).color(DIM));
                    });
                }
                Some(ws) if ws.is_empty() && self.tail_pending => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(egui::RichText::new("Catching the last few words…").color(DIM));
                    });
                }
                Some(ws) if ws.is_empty() => {
                    ui.label(egui::RichText::new("No speech found — you can still cut it by hand.").color(DIM));
                }
                Some(ws) => {
                    let mut clicked: Option<(usize, bool)> = None;
                    egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(3.0, 6.0);
                            ui.spacing_mut().button_padding = vec2(6.0, 3.0);
                            for (i, wd) in ws.iter().enumerate() {
                                let midt = (wd.start + wd.end) / 2.0;
                                let selected = midt >= self.sel.0.min(self.sel.1) && midt <= self.sel.0.max(self.sel.1);
                                let r = ui.selectable_label(selected, &wd.text).on_hover_text(format!("{} – {}", fmt_t(wd.start), fmt_t(wd.end)));
                                if r.clicked() {
                                    clicked = Some((i, ui.input(|i| i.modifiers.shift)));
                                }
                            }
                        });
                    });
                    if self.tail_pending {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(egui::RichText::new("catching the last few words…").size(12.0).color(DIM));
                        });
                    }
                    if let Some((i, ext)) = clicked {
                        self.select_word(i, ext);
                        // bring the word into view
                        let wd = &self.words.as_ref().unwrap()[i];
                        if wd.start < self.view.0 || wd.end > self.view.1 {
                            let a = (wd.start - span / 2.0).clamp(0.0, (dur - span).max(0.0));
                            self.view = (a, a + span);
                        }
                    }
                }
            }
        });

        // ---------- actions
        ui.add_space(6.0);
        let (a, b) = self.sel_samples();
        ui.horizontal(|ui| {
            let len = (b - a) as f32 / SR as f32;
            ui.label(egui::RichText::new(format!("{:.1}s selected", len)).font(bold(14.0)));
            ui.label(egui::RichText::new(format!("{} → {}", fmt_t(a as f32 / SR as f32), fmt_t(b as f32 / SR as f32))).color(DIM));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let can = b > a + 480;
                if ui.add_enabled(can, egui::Button::new(egui::RichText::new("+  Add to board").font(bold(15.0)).color(ON_ACCENT)).fill(GREEN).min_size(vec2(150.0, 36.0))).on_hover_text("Enter").clicked()
                    || (can && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !ui.ctx().wants_keyboard_input())
                {
                    action = EditorAction::AddToBoard { samples: with_fades(&self.mix[a..b]), name: if self.name.trim().is_empty() { format!("Clip {}", self.id) } else { self.name.trim().to_string() } };
                }
                let r = ui.add(egui::TextEdit::singleline(&mut self.name).hint_text("Name this sound").desired_width(220.0));
                if r.changed() {
                    self.name_touched = true;
                }
                if ui.add_enabled(can, egui::Button::new("🎤 Play into mic")).on_hover_text("Everyone hears it right now").clicked() {
                    shared.play_range(TAG_PREVIEW, self.mix.clone(), a, b, 1.0, true, true);
                }
                if shared.is_playing(TAG_PREVIEW) {
                    if ui.button("⏹ Stop").clicked() {
                        shared.stop_tag(TAG_PREVIEW);
                    }
                } else if ui.add_enabled(can, egui::Button::new("▶ Preview")).on_hover_text("Space").clicked()
                    || (can && ui.input(|i| i.key_pressed(egui::Key::Space)) && !ui.ctx().wants_keyboard_input())
                {
                    shared.play_range(TAG_PREVIEW, self.mix.clone(), a, b, 1.0, false, true);
                }
                if ui.add(egui::Button::new(egui::RichText::new("⟳").size(15.0))).on_hover_text("Re-transcribe").clicked() {
                    action = EditorAction::Retranscribe;
                }
            });
        });
        action
    }

    pub fn reset_words(&mut self) {
        self.words = None;
        self.tail_pending = false;
        self.status = "Transcribing…".into();
    }

    /// Add late-arriving words (the clip's tail) without duplicating.
    pub fn append_words(&mut self, more: Vec<Word>) {
        let ws = self.words.get_or_insert_with(Vec::new);
        let last_end = ws.last().map(|w| w.end).unwrap_or(0.0);
        ws.extend(more.into_iter().filter(|w| w.start >= last_end - 0.05));
        self.tail_pending = false;
    }
}

fn with_fades(s: &[f32]) -> Vec<f32> {
    let mut v = s.to_vec();
    let f = (SR as usize / 100).min(v.len() / 2); // 10ms
    for i in 0..f {
        let g = i as f32 / f as f32;
        v[i] *= g;
        let j = v.len() - 1 - i;
        v[j] *= g;
    }
    v
}

fn nice_step(raw: f32) -> f32 {
    for s in [0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0] {
        if s >= raw {
            return s;
        }
    }
    120.0
}

pub fn fmt_t(t: f32) -> String {
    let m = (t / 60.0) as u32;
    let s = t - m as f32 * 60.0;
    if m > 0 {
        format!("{m}:{s:05.2}")
    } else {
        format!("{s:.2}s")
    }
}

#[allow(dead_code)]
fn _p(_: Pos2) {}
