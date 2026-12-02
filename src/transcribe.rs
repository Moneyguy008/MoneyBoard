//! Offline speech-to-text (whisper.cpp).
//!
//! Two jobs share one model:
//!  * live: keeps transcribing the rolling buffer in the background, so a
//!    clip opens with its words already there;
//!  * clip jobs: the last couple of seconds of a fresh clip (not yet covered
//!    by live), or a full re-transcription.

use crate::audio::{Shared, SR};
use anyhow::{anyhow, Result};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

#[derive(Clone, Debug)]
pub struct Word {
    pub text: String,
    pub start: f32,
    pub end: f32,
}

/// A word on the absolute (mic) timeline.
#[derive(Clone, Debug)]
pub struct LiveWord {
    pub text: String,
    pub a: u64,
    pub b: u64,
}

#[derive(Default)]
pub struct Live {
    pub words: VecDeque<LiveWord>,
    /// everything before this point is final
    pub committed: u64,
}

#[derive(Clone)]
pub struct LiveCfg {
    pub enabled: bool,
    pub model: String,
    pub use_mic: bool,
    pub use_desk: bool,
}

pub struct Job {
    pub clip_id: u64,
    pub audio48k: Arc<Vec<f32>>,
    /// seconds into the clip where `audio48k` starts
    pub offset: f32,
    /// append to the clip's words (tail) instead of replacing them
    pub append: bool,
    pub model: String,
}

pub enum Msg {
    Status(String),
    Done { clip_id: u64, words: Vec<Word>, append: bool },
    Failed { clip_id: u64, err: String },
}

pub struct Transcriber {
    pub tx: Sender<Job>,
    pub rx: Receiver<Msg>,
    pub download_progress: Arc<AtomicU32>,
    pub live: Arc<Mutex<Live>>,
    pub live_cfg: Arc<Mutex<LiveCfg>>,
}

pub fn models_dir() -> PathBuf {
    crate::app_dir().join("models")
}

pub fn model_path(model: &str) -> PathBuf {
    models_dir().join(format!("ggml-{model}.bin"))
}

struct Engine {
    loaded: Option<(String, WhisperContext)>,
}

impl Transcriber {
    pub fn spawn(repaint: egui::Context, shared: Arc<Shared>, cfg: LiveCfg) -> Self {
        let (tx, job_rx) = unbounded::<Job>();
        let (msg_tx, rx) = unbounded::<Msg>();
        let progress = Arc::new(AtomicU32::new(0));
        let live: Arc<Mutex<Live>> = Default::default();
        let live_cfg = Arc::new(Mutex::new(cfg));
        let (prog, lv, lc) = (progress.clone(), live.clone(), live_cfg.clone());
        std::thread::Builder::new()
            .name("whisper".into())
            .spawn(move || {
                let mut eng = Engine { loaded: None };
                let mut last_live = Instant::now();
                let mut last_end: u64 = 0;
                let mut live_err_until = Instant::now();
                loop {
                    match job_rx.recv_timeout(Duration::from_millis(300)) {
                        Ok(job) => {
                            let r = clip_job(&mut eng, &job, &msg_tx, &prog, &repaint);
                            let _ = msg_tx.send(match r {
                                Ok(words) => Msg::Done { clip_id: job.clip_id, words, append: job.append },
                                Err(e) => Msg::Failed { clip_id: job.clip_id, err: format!("{e:#}") },
                            });
                            repaint.request_repaint();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    let c = lc.lock().clone();
                    if !c.enabled || last_live.elapsed() < Duration::from_millis(3500) || Instant::now() < live_err_until {
                        continue;
                    }
                    // only bother when there's a decent chunk of new audio
                    if shared.now_abs() < last_end + SR as u64 * 5 / 2 {
                        continue;
                    }
                    last_live = Instant::now();
                    last_end = shared.now_abs();
                    if let Err(e) = live_tick(&mut eng, &c, &shared, &lv, &prog, &repaint) {
                        let _ = msg_tx.send(Msg::Status(format!("Live captions paused: {e:#}")));
                        live_err_until = Instant::now() + Duration::from_secs(30);
                    }
                    repaint.request_repaint();
                }
            })
            .expect("spawn whisper thread");
        Self { tx, rx, download_progress: progress, live, live_cfg }
    }

    /// Words already transcribed live inside [a, b), relative to `a` in seconds,
    /// plus where final coverage ends (absolute).
    pub fn words_in(&self, a: u64, b: u64) -> (Vec<Word>, u64) {
        let l = self.live.lock();
        let words = l
            .words
            .iter()
            .filter(|w| w.a >= a && w.b <= b)
            .map(|w| Word { text: w.text.clone(), start: (w.a - a) as f32 / SR as f32, end: (w.b - a) as f32 / SR as f32 })
            .collect();
        (words, l.committed)
    }
}

fn ensure_model(eng: &mut Engine, model: &str, prog: &AtomicU32, repaint: &egui::Context, msg: Option<&Sender<Msg>>) -> Result<()> {
    let path = model_path(model);
    if !path.exists() {
        if let Some(m) = msg {
            let _ = m.send(Msg::Status(format!("Downloading speech model ({model}, one time)…")));
        }
        repaint.request_repaint();
        download(model, &path, prog, repaint)?;
    }
    if eng.loaded.as_ref().map(|(m, _)| m != model).unwrap_or(true) {
        eng.loaded = None; // free the old model first
        let ctx = WhisperContext::new_with_params(path.to_str().ok_or_else(|| anyhow!("bad path"))?, WhisperContextParameters::default())
            .map_err(|e| anyhow!("load model: {e:?}"))?;
        eng.loaded = Some((model.to_string(), ctx));
    }
    Ok(())
}

fn clip_job(eng: &mut Engine, job: &Job, msg: &Sender<Msg>, prog: &AtomicU32, repaint: &egui::Context) -> Result<Vec<Word>> {
    ensure_model(eng, &job.model, prog, repaint, Some(msg))?;
    let _ = msg.send(Msg::Status("Transcribing…".into()));
    repaint.request_repaint();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let mut w = whisper_words(&eng.loaded.as_ref().unwrap().1, &job.audio48k, job.model.ends_with(".en"), threads)?;
    for x in w.iter_mut() {
        x.start += job.offset;
        x.end += job.offset;
    }
    Ok(w)
}

fn live_tick(eng: &mut Engine, c: &LiveCfg, shared: &Shared, live: &Mutex<Live>, prog: &AtomicU32, repaint: &egui::Context) -> Result<()> {
    let now = shared.now_abs();
    let sr = SR as u64;
    let committed = live.lock().committed;
    let start = committed.max(now.saturating_sub(25 * sr));
    if now < start + 2 * sr {
        return Ok(());
    }
    let audio = shared.mix_range(start, now, c.use_mic, c.use_desk);
    let rms = (audio.iter().map(|x| x * x).sum::<f32>() / audio.len().max(1) as f32).sqrt();
    if rms < 0.002 {
        // silence: don't burn CPU, just move on
        if now > start + 4 * sr {
            live.lock().committed = now - sr;
        }
        return Ok(());
    }
    ensure_model(eng, &c.model, prog, repaint, None)?;
    // background work: stay light so games don't notice
    let threads = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) / 4).clamp(2, 4);
    let words = whisper_words(&eng.loaded.as_ref().unwrap().1, &audio, c.model.ends_with(".en"), threads)?;

    // words that ended a bit before "now" are final; the rest is re-done next tick
    let horizon = now.saturating_sub(sr * 3 / 2);
    let mut l = live.lock();
    let mut commit_to = start;
    let mut redo_from: Option<u64> = None;
    let n = words.len();
    for (i, w) in words.into_iter().enumerate() {
        let a = start + (w.start * SR as f32) as u64;
        let b = start + (w.end * SR as f32) as u64;
        let last = i + 1 == n;
        if redo_from.is_none() && b <= horizon && !last {
            l.words.push_back(LiveWord { text: w.text, a, b });
            commit_to = b;
        } else if redo_from.is_none() {
            redo_from = Some(a);
        }
    }
    // Always move forward so each pass only covers a few seconds:
    // next pass starts at the first unfinished word (or the horizon if no
    // speech was found), and never more than 8 s back.
    let next = match redo_from {
        Some(a) => a.max(commit_to),
        None if n == 0 => horizon,
        None => commit_to,
    };
    l.committed = next.max(now.saturating_sub(8 * sr)).max(l.committed);
    let keep_from = now.saturating_sub(crate::audio::MAX_BUFFER_SECS as u64 * sr);
    while l.words.front().map(|w| w.b < keep_from).unwrap_or(false) {
        l.words.pop_front();
    }
    Ok(())
}

fn whisper_words(ctx: &WhisperContext, audio48k: &[f32], english_only: bool, threads: usize) -> Result<Vec<Word>> {
    // 48k -> 16k: 3-tap box filter + decimate
    let mut audio: Vec<f32> = audio48k.chunks(3).map(|c| c.iter().sum::<f32>() / c.len() as f32).collect();
    if audio.len() < 16_000 {
        audio.resize(16_000, 0.0);
    }
    let pk = audio.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
    if pk > 1e-4 && pk < 0.5 {
        let g = 0.5 / pk;
        audio.iter_mut().for_each(|x| *x *= g);
    }
    // fresh state per run: holding one costs ~400 MB of RAM for little CPU gain
    let mut st = ctx.create_state().map_err(|e| anyhow!("{e:?}"))?;
    let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    // whisper always encodes a 30 s window; shrink it to the audio we actually
    // have (+ margin). Big CPU win for the short live/tail chunks.
    let secs = audio.len() as f32 / 16_000.0;
    if secs < 28.0 {
        p.set_audio_ctx((((secs / 30.0) * 1500.0).ceil() as i32 + 128).min(1500));
    }
    // no 5x "retry at higher temperature" loop: it's what made busy audio expensive
    p.set_temperature_inc(0.0);
    // people say ~3 words/s; a stuck model loops forever on a cut-off word
    p.set_max_tokens(((secs * 8.0) as i32 + 16).max(24));
    p.set_n_threads(threads as i32);
    p.set_language(Some(if english_only { "en" } else { "auto" }));
    p.set_token_timestamps(true);
    p.set_split_on_word(true);
    p.set_max_len(1); // one word per segment => word timestamps
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_special(false);
    p.set_print_timestamps(false);
    p.set_suppress_blank(true);
    p.set_no_context(true);
    st.full(p, &audio).map_err(|e| anyhow!("whisper: {e:?}"))?;
    let n = st.full_n_segments().map_err(|e| anyhow!("{e:?}"))?;
    let mut words: Vec<Word> = Vec::new();
    for i in 0..n {
        let text = match st.full_get_segment_text_lossy(i) {
            Ok(t) => t.trim().to_string(),
            Err(_) => continue,
        };
        if text.is_empty() || text.starts_with('[') || text.starts_with('(') {
            continue;
        }
        let t0 = st.full_get_segment_t0(i).unwrap_or(0) as f32 / 100.0;
        let t1 = st.full_get_segment_t1(i).unwrap_or(0) as f32 / 100.0;
        if text.chars().all(|c| c.is_ascii_punctuation()) {
            if let Some(w) = words.last_mut() {
                w.text.push_str(&text);
                w.end = w.end.max(t1);
            }
            continue;
        }
        words.push(Word { text, start: t0, end: t1.max(t0 + 0.05) });
    }
    Ok(words)
}

fn download(model: &str, dest: &PathBuf, prog: &AtomicU32, repaint: &egui::Context) -> Result<()> {
    std::fs::create_dir_all(dest.parent().unwrap())?;
    let url = format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{model}.bin");
    let resp = ureq::get(&url).call().map_err(|e| anyhow!("download failed: {e}"))?;
    let total: u64 = resp.header("Content-Length").and_then(|s| s.parse().ok()).unwrap_or(0);
    let tmp = dest.with_extension("part");
    let mut f = std::fs::File::create(&tmp)?;
    let mut r = resp.into_reader();
    let mut buf = vec![0u8; 1 << 16];
    let mut got = 0u64;
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        f.write_all(&buf[..n])?;
        got += n as u64;
        if total > 0 {
            prog.store(((got * 1000) / total) as u32, Ordering::Relaxed);
            repaint.request_repaint();
        }
    }
    drop(f);
    std::fs::rename(&tmp, dest)?;
    prog.store(1000, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod bench {
    use super::*;

    /// cargo test --release bench_live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_live() {
        let model = std::env::var("MB_MODEL").unwrap_or_else(|_| "base.en".into());
        let path = model_path(&model);
        let ctx = WhisperContext::new_with_params(path.to_str().unwrap(), WhisperContextParameters::default()).unwrap();
        let wav = std::env::var("MB_WAV").expect("MB_WAV");
        let audio = crate::audio::decode_file(std::path::Path::new(&wav)).unwrap();
        for secs in [4usize, 8, 20] {
            let n = (secs * SR as usize).min(audio.len());
            for threads in [2usize, 4] {
                let t = Instant::now();
                let w = whisper_words(&ctx, &audio[..n], true, threads).unwrap();
                let dt = t.elapsed().as_secs_f32();
                println!("{model} {secs:>2}s audio, {threads} threads: {:.2}s wall  ({} words) -> ~{:.0}% of one core per realtime second x threads", dt, w.len(), dt / secs as f32 * 100.0);
            }
        }
    }
}
