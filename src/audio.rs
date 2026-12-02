//! Audio engine: rolling history buffers (mic + PC loopback), the link to the
//! mic hook (sounds go straight into your real mic), and a monitor mixer so
//! you hear sounds yourself. Internal format: mono f32 @ 48 kHz.

use crate::proto;
use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SizedSample};
use parking_lot::Mutex;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SR: u32 = 48_000;
pub const MAX_BUFFER_SECS: u32 = 300;
pub const TAG_PREVIEW: u64 = u64::MAX;

// ---------------------------------------------------------------- history ring

pub const PEAKS_PER_SEC: usize = 50;
const PEAK_BLOCK: usize = SR as usize / PEAKS_PER_SEC;

pub struct History {
    buf: Vec<f32>,
    write: usize,
    filled: usize,
    total: u64,
    start: Option<Instant>,
    peaks: std::collections::VecDeque<f32>,
    pk_acc: f32,
    pk_n: usize,
}

impl History {
    pub fn new(secs: u32) -> Self {
        Self {
            buf: vec![0.0; (secs.max(1) * SR) as usize],
            write: 0,
            filled: 0,
            total: 0,
            start: None,
            peaks: std::collections::VecDeque::with_capacity(MAX_BUFFER_SECS as usize * PEAKS_PER_SEC),
            pk_acc: 0.0,
            pk_n: 0,
        }
    }

    fn push_raw(&mut self, s: &[f32]) {
        let cap = self.buf.len();
        for &x in s {
            self.buf[self.write] = x;
            self.write = (self.write + 1) % cap;
            self.pk_acc = self.pk_acc.max(x.abs());
            self.pk_n += 1;
            if self.pk_n == PEAK_BLOCK {
                if self.peaks.len() >= MAX_BUFFER_SECS as usize * PEAKS_PER_SEC {
                    self.peaks.pop_front();
                }
                self.peaks.push_back(self.pk_acc);
                self.pk_acc = 0.0;
                self.pk_n = 0;
            }
        }
        self.filled = (self.filled + s.len()).min(cap);
        self.total += s.len() as u64;
    }

    /// Pad with silence if this stream fell behind the clock
    /// (PC-audio capture delivers nothing while the PC is silent).
    pub fn catch_up(&mut self, incoming: usize) {
        let now = Instant::now();
        let start = *self.start.get_or_insert(now);
        let expected = (now.duration_since(start).as_secs_f64() * SR as f64) as u64;
        let have = self.total + incoming as u64;
        if expected > have + (SR as u64 / 5) {
            let gap = ((expected - have) as usize).min(self.buf.len());
            self.push_raw(&vec![0.0; gap]);
        }
    }

    pub fn push(&mut self, s: &[f32]) {
        self.catch_up(s.len());
        self.push_raw(s);
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// Last `n` loudness peaks (one per 20 ms), oldest first.
    pub fn peaks_last(&self, n: usize) -> Vec<f32> {
        let have = self.peaks.len();
        let mut v = vec![0.0; n.saturating_sub(have)];
        v.extend(self.peaks.iter().skip(have.saturating_sub(n)).copied());
        v
    }

    /// Samples in absolute range [a, b) of this stream's timeline (silence where gone).
    pub fn range(&self, a: u64, b: u64) -> Vec<f32> {
        let cap = self.buf.len() as u64;
        let oldest = self.total - self.filled as u64;
        (a..b)
            .map(|i| {
                if i < oldest || i >= self.total {
                    0.0
                } else {
                    let back = self.total - i; // 1..=filled
                    self.buf[((self.write as u64 + cap - back) % cap) as usize]
                }
            })
            .collect()
    }

    pub fn last(&self, n: usize) -> Vec<f32> {
        let cap = self.buf.len();
        let n = n.min(cap);
        let mut out = vec![0.0; n];
        let avail = self.filled.min(n);
        let start = (self.write + cap - avail) % cap;
        for i in 0..avail {
            out[n - avail + i] = self.buf[(start + i) % cap];
        }
        out
    }
}

// ---------------------------------------------------------------- link to the mic hook

pub struct ApoLink {
    view: *mut u8,
    handle: isize,
    slot_tag: [u64; proto::SLOTS],
    slot_end: [Instant; proto::SLOTS],
    slot_dur: [f32; proto::SLOTS],
    next: usize,
    last_hb: u64,
    last_hb_change: Instant,
    last_try: Instant,
}
unsafe impl Send for ApoLink {}

impl ApoLink {
    fn new() -> Self {
        let now = Instant::now();
        let mut l = Self {
            view: std::ptr::null_mut(),
            handle: 0,
            slot_tag: [0; proto::SLOTS],
            slot_end: [now; proto::SLOTS],
            slot_dur: [0.0; proto::SLOTS],
            next: 0,
            last_hb: 0,
            last_hb_change: now - Duration::from_secs(60),
            last_try: now - Duration::from_secs(60),
        };
        l.try_open();
        l
    }

    fn try_open(&mut self) {
        use windows::core::PCWSTR;
        use windows::Win32::System::Memory::{MapViewOfFile, OpenFileMappingW, FILE_MAP_ALL_ACCESS};
        if !self.view.is_null() || self.last_try.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.last_try = Instant::now();
        unsafe {
            let name: Vec<u16> = proto::MAP_NAME.encode_utf16().chain(Some(0)).collect();
            let Ok(h) = OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())) else { return };
            let v = MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, proto::TOTAL_SIZE);
            if v.Value.is_null() {
                let _ = windows::Win32::Foundation::CloseHandle(h);
                return;
            }
            self.view = v.Value as *mut u8;
            self.handle = h.0 as isize;
        }
    }

    fn hdr(&self) -> Option<&proto::Header> {
        if self.view.is_null() {
            None
        } else {
            Some(unsafe { &*(self.view as *const proto::Header) })
        }
    }

    /// True while some app (Discord…) is actively recording through the hook.
    pub fn live(&mut self) -> bool {
        self.try_open();
        let Some(h) = self.hdr() else { return false };
        let hb = h.heartbeat.load(Ordering::Relaxed);
        if hb != self.last_hb {
            self.last_hb = hb;
            self.last_hb_change = Instant::now();
        }
        self.last_hb_change.elapsed() < Duration::from_millis(600)
    }

    fn play(&mut self, tag: u64, data: &[f32], gain: f32, master: f32) {
        self.try_open();
        let Some(_) = self.hdr() else { return };
        let now = Instant::now();
        // same sound already in a slot -> restart it there, else a free/oldest slot
        let slot = self.slot_tag.iter().position(|&t| t == tag && t != 0).unwrap_or_else(|| {
            (0..proto::SLOTS).find(|&i| self.slot_end[i] <= now).unwrap_or_else(|| {
                let s = self.next;
                self.next = (self.next + 1) % proto::SLOTS;
                s
            })
        });
        let len = data.len().min(proto::SLOT_CAP);
        unsafe {
            let h = &*(self.view as *const proto::Header);
            // (no stop signal here: a new `seq` already restarts the slot, and the
            // hook applies `stop` after `seq`, so sending both would cancel the sound)
            std::ptr::copy_nonoverlapping(data.as_ptr(), proto::slot_data(self.view, slot), len);
            h.master.store(master.to_bits(), Ordering::Relaxed);
            h.slots[slot].len.store(len as u32, Ordering::Relaxed);
            h.slots[slot].gain.store(gain.to_bits(), Ordering::Relaxed);
            h.slots[slot].seq.fetch_add(1, Ordering::AcqRel);
        }
        self.slot_tag[slot] = tag.max(1);
        self.slot_end[slot] = now + Duration::from_secs_f64(len as f64 / SR as f64);
        self.slot_dur[slot] = len as f32 / SR as f32;
    }

    /// Push the live voice-changer settings to the hook.
    pub fn set_voice(&mut self, on: bool, v: &crate::fx::VoiceCfg) {
        self.try_open();
        let Some(h) = self.hdr() else { return };
        h.voice_pitch.store(v.pitch.to_bits(), Ordering::Relaxed);
        h.voice_robot.store(v.robot as u32, Ordering::Relaxed);
        h.voice_echo.store(v.echo.to_bits(), Ordering::Relaxed);
        h.voice_loud.store(v.loud as u32, Ordering::Relaxed);
        h.voice_gain.store(v.gain.to_bits(), Ordering::Relaxed);
        h.voice_on.store(on as u32, Ordering::Release);
    }

    fn stop(&mut self, tag: Option<u64>) {
        let now = Instant::now();
        for i in 0..proto::SLOTS {
            if tag.map(|t| self.slot_tag[i] == t).unwrap_or(true) {
                if let Some(h) = self.hdr() {
                    h.slots[i].stop.fetch_add(1, Ordering::AcqRel);
                }
                self.slot_end[i] = now;
                self.slot_tag[i] = 0;
            }
        }
    }

    fn progress(&self, tag: u64) -> Option<f32> {
        let now = Instant::now();
        (0..proto::SLOTS).find(|&i| self.slot_tag[i] == tag && self.slot_end[i] > now).map(|i| {
            let left = (self.slot_end[i] - now).as_secs_f32();
            (1.0 - left / self.slot_dur[i].max(0.001)).clamp(0.0, 1.0)
        })
    }

    fn is_playing(&self, tag: u64) -> bool {
        let now = Instant::now();
        (0..proto::SLOTS).any(|i| self.slot_tag[i] == tag && self.slot_end[i] > now)
    }
}

// ---------------------------------------------------------------- monitor mixer

pub struct Voice {
    pub tag: u64,
    pub data: Arc<Vec<f32>>,
    pub pos: f64,
    pub end: usize,
    pub gain: f32,
}

#[derive(Default)]
pub struct Mixer {
    pub voices: Vec<Voice>,
}

// ---------------------------------------------------------------- shared state

pub struct Shared {
    pub mic: Mutex<History>,
    pub desk: Mutex<History>,
    pub mon: Mutex<Mixer>,
    pub apo: Mutex<ApoLink>,
    pub mic_level: AtomicU32,
    pub desk_level: AtomicU32,
    pub board_vol: AtomicU32,
    pub monitor_vol: AtomicU32,
    pub buffer_secs: AtomicU32,
    pub preview_pos: AtomicU64,
    pub mon_on: AtomicBool,
    /// live voice changer on/off (the hotkey flips this from any app)
    pub voice_on: AtomicBool,
    /// quick "don't play sounds in my headphones" switch (others still hear them)
    pub mon_muted: AtomicBool,
}

fn ld(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}
fn st(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed)
}

impl Shared {
    pub fn new(buffer_secs: u32) -> Arc<Self> {
        Arc::new(Self {
            mic: Mutex::new(History::new(buffer_secs)),
            desk: Mutex::new(History::new(buffer_secs)),
            mon: Mutex::new(Mixer::default()),
            apo: Mutex::new(ApoLink::new()),
            mic_level: AtomicU32::new(0),
            desk_level: AtomicU32::new(0),
            board_vol: AtomicU32::new(1f32.to_bits()),
            monitor_vol: AtomicU32::new(0.6f32.to_bits()),
            buffer_secs: AtomicU32::new(buffer_secs),
            preview_pos: AtomicU64::new(0),
            mon_on: AtomicBool::new(false),
            voice_on: AtomicBool::new(false),
            mon_muted: AtomicBool::new(false),
        })
    }

    pub fn level(&self, which: u8) -> f32 {
        ld(if which == 0 { &self.mic_level } else { &self.desk_level })
    }
    pub fn set_board_vol(&self, v: f32) {
        st(&self.board_vol, v)
    }
    pub fn set_monitor_vol(&self, v: f32) {
        st(&self.monitor_vol, v)
    }

    pub fn set_buffer_secs(&self, secs: u32) {
        let secs = secs.clamp(5, MAX_BUFFER_SECS);
        if self.buffer_secs.swap(secs, Ordering::Relaxed) == secs {
            return;
        }
        for h in [&self.mic, &self.desk] {
            let mut g = h.lock();
            let keep = g.last((secs * SR) as usize);
            let mut n = History::new(secs);
            n.start = g.start;
            n.total = g.total.saturating_sub(keep.len() as u64);
            let filled = g.filled.min(keep.len());
            n.push_raw(&keep);
            n.filled = filled;
            n.peaks = std::mem::take(&mut g.peaks);
            *g = n;
        }
    }

    /// Current position on the mic timeline (samples since start).
    pub fn now_abs(&self) -> u64 {
        let mut g = self.mic.lock();
        g.catch_up(0);
        g.total()
    }

    /// Mixed audio for [a, b) on the mic timeline.
    pub fn mix_range(&self, a: u64, b: u64, use_mic: bool, use_desk: bool) -> Vec<f32> {
        let mut out = vec![0.0f32; b.saturating_sub(a) as usize];
        let mic_total = self.mic.lock().total();
        if use_mic {
            for (o, x) in out.iter_mut().zip(self.mic.lock().range(a, b)) {
                *o += x;
            }
        }
        if use_desk {
            let mut d = self.desk.lock();
            d.catch_up(0);
            let off = d.total() as i64 - mic_total as i64;
            let (da, db) = ((a as i64 + off).max(0) as u64, (b as i64 + off).max(0) as u64);
            for (o, x) in out.iter_mut().zip(d.range(da, db)) {
                *o += x;
            }
        }
        out
    }

    /// Grab the last N seconds as (mic, desktop, timeline position of the end).
    pub fn snapshot(&self) -> (Vec<f32>, Vec<f32>, u64) {
        let n = (self.buffer_secs.load(Ordering::Relaxed) * SR) as usize;
        let (mic, end) = {
            let mut g = self.mic.lock();
            g.catch_up(0);
            (g.last(n), g.total())
        };
        let desk = {
            let mut g = self.desk.lock();
            g.catch_up(0);
            g.last(n)
        };
        (mic, desk, end)
    }

    /// 0..1 playback progress of a sound, if it is playing.
    pub fn progress(&self, tag: u64) -> Option<f32> {
        if let Some(p) = self.apo.lock().progress(tag) {
            return Some(p);
        }
        let m = self.mon.lock();
        m.voices.iter().find(|v| v.tag == tag).map(|v| (v.pos as f32 / v.end.max(1) as f32).clamp(0.0, 1.0))
    }

    pub fn play(&self, tag: u64, data: Arc<Vec<f32>>, gain: f32, to_mic: bool, to_monitor: bool) {
        let end = data.len();
        self.play_range(tag, data, 0, end, gain, to_mic, to_monitor);
    }

    /// to_mic: into your real microphone via the hook (what Discord hears).
    #[allow(clippy::too_many_arguments)]
    pub fn play_range(&self, tag: u64, data: Arc<Vec<f32>>, start: usize, end: usize, gain: f32, to_mic: bool, to_monitor: bool) {
        let end = end.min(data.len());
        let start = start.min(end);
        if to_mic {
            self.apo.lock().play(tag, &data[start..end], gain, ld(&self.board_vol));
        }
        if to_monitor && self.mon_on.load(Ordering::Relaxed) {
            let mut m = self.mon.lock();
            m.voices.retain(|v| v.tag != tag);
            m.voices.push(Voice { tag, data, pos: start as f64, end, gain });
        }
    }

    pub fn stop_tag(&self, tag: u64) {
        self.apo.lock().stop(Some(tag));
        self.mon.lock().voices.retain(|v| v.tag != tag);
    }

    pub fn stop_all(&self) {
        self.apo.lock().stop(None);
        self.mon.lock().voices.clear();
    }

    pub fn is_playing(&self, tag: u64) -> bool {
        self.apo.lock().is_playing(tag) || self.mon.lock().voices.iter().any(|v| v.tag == tag)
    }
}

// ---------------------------------------------------------------- devices

fn find_input(name: &str) -> Option<cpal::Device> {
    let host = cpal::default_host();
    if name.is_empty() {
        return host.default_input_device();
    }
    host.input_devices().ok()?.find(|d| d.name().map(|n| n == name).unwrap_or(false)).or_else(|| host.default_input_device())
}

struct Resampler {
    step: f64,
    pos: f64,
    last: f32,
}

impl Resampler {
    fn new(in_rate: u32) -> Self {
        Self { step: in_rate as f64 / SR as f64, pos: 0.0, last: 0.0 }
    }
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        out.clear();
        if (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
            return;
        }
        let len = input.len();
        if len == 0 {
            return;
        }
        let at = |i: usize| if i == 0 { self.last } else { input[i - 1] };
        while self.pos < len as f64 {
            let i = self.pos as usize;
            let f = (self.pos - i as f64) as f32;
            let a = at(i);
            let b = at(i + 1);
            out.push(a + (b - a) * f);
            self.pos += self.step;
        }
        self.pos -= len as f64;
        self.last = input[len - 1];
    }
}

fn peak(s: &[f32]) -> f32 {
    s.iter().fold(0.0f32, |m, &x| m.max(x.abs()))
}

fn decay(a: &AtomicU32, p: f32) {
    let old = ld(a);
    st(a, if p > old { p } else { old * 0.85 + p * 0.15 });
}

fn build_input<T>(device: &cpal::Device, config: &cpal::StreamConfig, shared: Arc<Shared>, is_mic: bool) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let ch = config.channels as usize;
    let mut rs = Resampler::new(config.sample_rate.0);
    let mut mono = Vec::with_capacity(4096);
    let mut out = Vec::with_capacity(4096);
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _| {
            mono.clear();
            for frame in data.chunks(ch) {
                mono.push(frame.iter().map(|&x| f32::from_sample(x)).sum::<f32>() / ch as f32);
            }
            rs.process(&mono, &mut out);
            if is_mic {
                decay(&shared.mic_level, peak(&out));
                shared.mic.lock().push(&out);
            } else {
                decay(&shared.desk_level, peak(&out));
                shared.desk.lock().push(&out);
            }
        },
        |e| eprintln!("input stream error: {e}"),
        None,
    )?;
    Ok(stream)
}

fn build_monitor<T>(device: &cpal::Device, config: &cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let ch = config.channels as usize;
    let step = SR as f64 / config.sample_rate.0 as f64;
    let mut mix = Vec::with_capacity(4096);
    let stream = device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            let frames = data.len() / ch;
            mix.clear();
            mix.resize(frames, 0.0f32);
            // muting takes effect instantly, even mid-sound
            let vol = if shared.mon_muted.load(Ordering::Relaxed) { 0.0 } else { ld(&shared.monitor_vol) };
            {
                let mut mx = shared.mon.lock();
                for v in mx.voices.iter_mut() {
                    let g = v.gain * vol;
                    for m in mix.iter_mut() {
                        let i = v.pos as usize;
                        if i + 1 >= v.end {
                            v.pos = v.end as f64;
                            break;
                        }
                        let f = (v.pos - i as f64) as f32;
                        *m += (v.data[i] + (v.data[i + 1] - v.data[i]) * f) * g;
                        v.pos += step;
                    }
                    if v.tag == TAG_PREVIEW {
                        shared.preview_pos.store(v.pos.to_bits(), Ordering::Relaxed);
                    }
                }
                mx.voices.retain(|v| (v.pos as usize) + 1 < v.end);
            }
            for (frame, &m) in data.chunks_mut(ch).zip(mix.iter()) {
                let s = T::from_sample(m.clamp(-1.0, 1.0));
                frame.iter_mut().for_each(|x| *x = s);
            }
        },
        |e| eprintln!("output stream error: {e}"),
        None,
    )?;
    Ok(stream)
}

macro_rules! by_format {
    ($fmt:expr, $f:ident, $($args:expr),*) => {
        match $fmt {
            cpal::SampleFormat::F32 => $f::<f32>($($args),*),
            cpal::SampleFormat::I16 => $f::<i16>($($args),*),
            cpal::SampleFormat::U16 => $f::<u16>($($args),*),
            cpal::SampleFormat::I32 => $f::<i32>($($args),*),
            f => Err(anyhow!("unsupported sample format {f:?}")),
        }
    };
}

#[derive(Default)]
pub struct Streams {
    _mic: Option<cpal::Stream>,
    _pc: Option<cpal::Stream>,
    _mon: Option<cpal::Stream>,
}

impl Streams {
    pub fn rebuild(&mut self, shared: &Arc<Shared>, mic: &str, record_pc: bool, monitor: bool) -> Vec<String> {
        *self = Streams::default();
        shared.mon_on.store(false, Ordering::Relaxed);
        let mut errs = Vec::new();
        let host = cpal::default_host();

        match (|| -> Result<cpal::Stream> {
            let dev = find_input(mic).context("no microphone found")?;
            let cfg = dev.default_input_config()?;
            let s = by_format!(cfg.sample_format(), build_input, &dev, &cfg.config(), shared.clone(), true)?;
            s.play()?;
            Ok(s)
        })() {
            Ok(s) => self._mic = Some(s),
            Err(e) => errs.push(format!("Mic: {e:#}")),
        }
        if record_pc {
            // WASAPI loopback: an input stream opened on the speakers
            match (|| -> Result<cpal::Stream> {
                let dev = host.default_output_device().context("no speakers")?;
                let cfg = dev.default_output_config()?;
                let s = by_format!(cfg.sample_format(), build_input, &dev, &cfg.config(), shared.clone(), false)?;
                s.play()?;
                Ok(s)
            })() {
                Ok(s) => self._pc = Some(s),
                Err(e) => errs.push(format!("PC audio: {e:#}")),
            }
        }
        if monitor {
            match (|| -> Result<cpal::Stream> {
                let dev = host.default_output_device().context("no speakers")?;
                let cfg = dev.default_output_config()?;
                let s = by_format!(cfg.sample_format(), build_monitor, &dev, &cfg.config(), shared.clone())?;
                s.play()?;
                Ok(s)
            })() {
                Ok(s) => {
                    self._mon = Some(s);
                    shared.mon_on.store(true, Ordering::Relaxed);
                }
                Err(e) => errs.push(format!("Headphones: {e:#}")),
            }
        }
        errs
    }
}

// ---------------------------------------------------------------- files

pub fn resample_offline(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let step = from as f64 / to as f64;
    let n = ((input.len() as f64) / step) as usize;
    let last = input.len() - 1;
    (0..n)
        .map(|k| {
            let p = k as f64 * step;
            let i = p as usize;
            let f = (p - i as f64) as f32;
            let a = input[i.min(last)];
            let b = input[(i + 1).min(last)];
            a + (b - a) * f
        })
        .collect()
}

/// Decode mp3/wav/ogg/flac/m4a into mono 48k f32.
pub fn decode_file(path: &Path) -> Result<Vec<f32>> {
    let bytes = std::fs::read(path).with_context(|| format!("open {}", path.display()))?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_string();
    decode_bytes(bytes, &ext)
}

/// Decode audio held in memory (e.g. a sound streamed from the internet).
pub fn decode_bytes(bytes: Vec<u8>, ext: &str) -> Result<Vec<f32>> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
    use symphonia::core::errors::Error as SErr;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(bytes)), Default::default());
    let mut hint = Hint::new();
    if !ext.is_empty() {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe().format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())?;
    let mut format = probed.format;
    let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL).ok_or_else(|| anyhow!("no audio track"))?;
    let track_id = track.id;
    let mut rate = track.codec_params.sample_rate.unwrap_or(SR);
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    let mut out = Vec::new();
    while let Ok(packet) = format.next_packet() {
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buf) => {
                let spec = *buf.spec();
                rate = spec.rate;
                let ch = spec.channels.count().max(1);
                let mut sb = SampleBuffer::<f32>::new(buf.capacity() as u64, spec);
                sb.copy_interleaved_ref(buf);
                for f in sb.samples().chunks(ch) {
                    out.push(f.iter().sum::<f32>() / ch as f32);
                }
            }
            Err(SErr::DecodeError(_)) => continue,
            Err(_) => break,
        }
    }
    if out.is_empty() {
        return Err(anyhow!("no audio decoded"));
    }
    Ok(resample_offline(&out, rate, SR))
}

pub fn save_wav(path: &Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec { channels: 1, sample_rate: SR, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16)?;
    }
    w.finalize()?;
    Ok(())
}
