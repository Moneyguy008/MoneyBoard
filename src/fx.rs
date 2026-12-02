//! Per-sound effects. Always rendered from the untouched original, so you
//! can change or remove them any time.

use crate::audio::SR;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Fx {
    /// semitones, -12..=12
    pub pitch: f32,
    /// tempo multiplier, 0.5..=2.0 (pitch unchanged)
    pub speed: f32,
    pub reverse: bool,
    /// 0..=1
    pub echo: f32,
    pub robot: bool,
    pub loud: bool,
}

impl Default for Fx {
    fn default() -> Self {
        Self { pitch: 0.0, speed: 1.0, reverse: false, echo: 0.0, robot: false, loud: false }
    }
}

impl Fx {
    pub fn is_plain(&self) -> bool {
        *self == Fx::default()
    }

    /// Name of the matching preset, or "Custom".
    pub fn label(&self) -> Option<&'static str> {
        if self.is_plain() {
            return None;
        }
        presets().into_iter().find(|p| &p.2 == self).map(|p| p.1).or(Some("Custom"))
    }
}

/// Live voice-changer settings (applied to your mic in real time).
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct VoiceCfg {
    pub pitch: f32,
    pub robot: bool,
    pub echo: f32,
    pub loud: bool,
    pub gain: f32,
}

impl Default for VoiceCfg {
    fn default() -> Self {
        Self { pitch: 0.0, robot: false, echo: 0.0, loud: false, gain: 1.0 }
    }
}

pub fn voice_presets() -> Vec<(&'static str, &'static str, VoiceCfg)> {
    let d = VoiceCfg::default();
    vec![
        ("🐿", "Chipmunk", VoiceCfg { pitch: 8.0, ..d.clone() }),
        ("👶", "Kid", VoiceCfg { pitch: 4.0, ..d.clone() }),
        ("🐻", "Deep", VoiceCfg { pitch: -6.0, ..d.clone() }),
        ("😈", "Demon", VoiceCfg { pitch: -10.0, echo: 0.35, ..d.clone() }),
        ("🤖", "Robot", VoiceCfg { robot: true, ..d.clone() }),
        ("〰", "Echo", VoiceCfg { echo: 0.6, ..d.clone() }),
        ("💥", "Earrape", VoiceCfg { loud: true, ..d.clone() }),
        ("👾", "Alien", VoiceCfg { pitch: 5.0, robot: true, ..d.clone() }),
        ("🏟", "Stadium", VoiceCfg { echo: 0.85, gain: 1.2, ..d.clone() }),
    ]
}

/// (icon, name, settings)
pub fn presets() -> Vec<(&'static str, &'static str, Fx)> {
    let d = Fx::default();
    vec![
        ("○", "Normal", d.clone()),
        ("🐿", "Chipmunk", Fx { pitch: 8.0, speed: 1.15, ..d.clone() }),
        ("🐻", "Deep", Fx { pitch: -6.0, speed: 0.95, ..d.clone() }),
        ("⏩", "Fast", Fx { speed: 1.6, ..d.clone() }),
        ("🐢", "Slow-mo", Fx { pitch: -3.0, speed: 0.6, ..d.clone() }),
        ("⏪", "Reverse", Fx { reverse: true, ..d.clone() }),
        ("〰", "Echo", Fx { echo: 0.6, ..d.clone() }),
        ("🤖", "Robot", Fx { robot: true, ..d.clone() }),
        ("💥", "Earrape", Fx { loud: true, ..d.clone() }),
    ]
}

pub fn render(raw: &[f32], fx: &Fx) -> Vec<f32> {
    if fx.is_plain() || raw.len() < 2 {
        return raw.to_vec();
    }
    let mut x: Vec<f32>;
    let p = 2f64.powf(fx.pitch.clamp(-12.0, 12.0) as f64 / 12.0);
    let speed = (fx.speed as f64).clamp(0.5, 2.0);
    if (p - 1.0).abs() > 1e-3 {
        // resample (changes pitch+length), then stretch the length back
        x = resample(raw, p);
        x = wsola(&x, p / speed);
    } else if (speed - 1.0).abs() > 1e-3 {
        x = wsola(raw, 1.0 / speed);
    } else {
        x = raw.to_vec();
    }
    if fx.reverse {
        x.reverse();
    }
    if fx.robot {
        let f = 55.0 * std::f32::consts::TAU / SR as f32;
        for (i, s) in x.iter_mut().enumerate() {
            let m = (i as f32 * f).sin();
            *s = *s * m * 0.85 + *s * 0.15;
        }
        normalize(&mut x, 0.9);
    }
    if fx.echo > 0.001 {
        let d = (SR as f32 * 0.21) as usize;
        let fb = fx.echo.clamp(0.0, 1.0) * 0.55;
        let tail = (SR as f32 * (0.4 + 1.6 * fx.echo)) as usize;
        x.resize(x.len() + tail, 0.0);
        for i in d..x.len() {
            x[i] += x[i - d] * fb;
        }
        normalize(&mut x, 0.95);
    }
    if fx.loud {
        for s in x.iter_mut() {
            *s = (*s * 9.0).tanh() * 0.97;
        }
    }
    x
}

fn normalize(x: &mut [f32], max: f32) {
    let pk = x.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
    if pk > max {
        let g = max / pk;
        x.iter_mut().for_each(|v| *v *= g);
    }
}

/// Play `x` `ratio` times faster (linear interpolation).
fn resample(x: &[f32], ratio: f64) -> Vec<f32> {
    let n = (x.len() as f64 / ratio) as usize;
    let last = x.len() - 1;
    (0..n)
        .map(|k| {
            let p = k as f64 * ratio;
            let i = p as usize;
            let f = (p - i as f64) as f32;
            let a = x[i.min(last)];
            let b = x[(i + 1).min(last)];
            a + (b - a) * f
        })
        .collect()
}

/// WSOLA time-stretch: output is `stretch` times as long, same pitch.
fn wsola(x: &[f32], stretch: f64) -> Vec<f32> {
    const N: usize = 1536; // ~32 ms frames
    const HS: usize = N / 2;
    const TOL: isize = 240;
    if (stretch - 1.0).abs() < 1e-3 || x.len() < N * 2 {
        return if x.len() < N * 2 { resample(x, 1.0 / stretch) } else { x.to_vec() };
    }
    let ha = HS as f64 / stretch;
    let target = (x.len() as f64 * stretch) as usize;
    let mut y = vec![0.0f32; target + N];
    let mut wsum = vec![0.0f32; target + N];
    let win: Vec<f32> = (0..N).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos()).collect();
    let len = x.len() as isize;
    let mut prev: isize = 0;
    let mut k = 0usize;
    loop {
        let out = k * HS;
        let nominal = (k as f64 * ha) as isize;
        if nominal + N as isize >= len || out + N > y.len() {
            break;
        }
        let best = if k == 0 {
            nominal
        } else {
            let natural = prev + HS as isize;
            if natural + N as isize >= len {
                nominal
            } else {
                let mut best = nominal;
                let mut best_c = f32::MIN;
                let mut d = -TOL;
                while d <= TOL {
                    let c0 = nominal + d;
                    if c0 >= 0 && c0 + N as isize <= len {
                        let (a, b) = (c0 as usize, natural as usize);
                        let mut c = 0.0f32;
                        let mut j = 0;
                        while j < N {
                            c += x[a + j] * x[b + j];
                            j += 8;
                        }
                        if c > best_c {
                            best_c = c;
                            best = c0;
                        }
                    }
                    d += 4;
                }
                best
            }
        };
        let b = best as usize;
        for j in 0..N {
            y[out + j] += x[b + j] * win[j];
            wsum[out + j] += win[j];
        }
        prev = best;
        k += 1;
    }
    for (v, w) in y.iter_mut().zip(wsum.iter()) {
        if *w > 1e-3 {
            *v /= *w;
        }
    }
    y.truncate(target);
    y
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_render_clean() {
        // 2 s of a 220 Hz tone
        let raw: Vec<f32> = (0..SR as usize * 2).map(|i| (i as f32 * 220.0 * std::f32::consts::TAU / SR as f32).sin() * 0.5).collect();
        for (_, name, f) in presets() {
            let t = std::time::Instant::now();
            let out = render(&raw, &f);
            let secs = out.len() as f32 / SR as f32;
            let pk = out.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
            assert!(out.iter().all(|v| v.is_finite()), "{name}: NaN");
            assert!(pk <= 1.0 && pk > 0.05, "{name}: peak {pk}");
            let expect = 2.0 / f.speed + if f.echo > 0.0 { 0.4 + 1.6 * f.echo } else { 0.0 };
            assert!((secs - expect).abs() < 0.15, "{name}: {secs}s vs {expect}s");
            println!("{name:<9} {secs:.2}s  peak {pk:.2}  {:?}", t.elapsed());
        }
    }
}
