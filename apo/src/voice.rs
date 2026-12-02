//! Live voice changer, run on the mic signal inside the audio engine.
//! All buffers are allocated in `new` (LockForProcess); `process` never allocates.

pub struct VoiceParams {
    pub pitch: f32, // semitones
    pub robot: bool,
    pub echo: f32, // 0..1
    pub loud: bool,
    pub gain: f32,
}

pub struct VoiceFx {
    rate: f32,
    // pitch shifter (two crossfaded taps on a delay line)
    line: Vec<f32>,
    w: usize,
    phase: f32,
    win: f32,
    // echo
    echo: Vec<f32>,
    ew: usize,
    // robot
    ring: f32,
}

impl VoiceFx {
    pub fn new(rate: f32) -> Self {
        let win = (rate * 0.045).max(256.0); // ~45 ms grains
        Self {
            rate,
            line: vec![0.0; (win as usize * 2 + 8).next_power_of_two()],
            w: 0,
            phase: 0.0,
            win,
            echo: vec![0.0; (rate * 0.23) as usize + 1],
            ew: 0,
            ring: 0.0,
        }
    }

    #[inline]
    fn tap(&self, delay: f32) -> f32 {
        let mask = self.line.len() - 1;
        let pos = self.w as f32 - 1.0 - delay;
        let pos = if pos < 0.0 { pos + self.line.len() as f32 } else { pos };
        let i = pos as usize;
        let f = pos - i as f32;
        let a = self.line[i & mask];
        let b = self.line[(i + 1) & mask];
        a + (b - a) * f
    }

    /// One mono sample in, one out.
    #[inline]
    pub fn sample(&mut self, x: f32, p: &VoiceParams) -> f32 {
        let mut y = x;

        if p.pitch.abs() > 0.05 {
            let mask = self.line.len() - 1;
            self.line[self.w & mask] = x;
            self.w = self.w.wrapping_add(1);
            let ratio = 2f32.powf(p.pitch / 12.0);
            // delay sweeps through the window; two taps half a window apart,
            // crossfaded with sin^2/cos^2 so the total gain stays 1
            self.phase += (1.0 - ratio) / self.win;
            self.phase -= self.phase.floor();
            let p2 = (self.phase + 0.5).fract();
            let g1 = (std::f32::consts::PI * self.phase).sin().powi(2);
            let g2 = 1.0 - g1;
            y = self.tap(self.phase * self.win) * g1 + self.tap(p2 * self.win) * g2;
        }

        if p.robot {
            self.ring += 55.0 * std::f32::consts::TAU / self.rate;
            if self.ring > std::f32::consts::TAU {
                self.ring -= std::f32::consts::TAU;
            }
            y = y * self.ring.sin() * 1.6;
        }

        if p.echo > 0.01 {
            let d = self.echo[self.ew];
            let out = y + d * 0.6;
            self.echo[self.ew] = y + d * (p.echo * 0.6);
            self.ew = (self.ew + 1) % self.echo.len();
            y = out;
        }

        y *= p.gain;
        if p.loud {
            y = (y * 9.0).tanh() * 0.97;
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Perceived pitch: median of autocorrelation pitch over short frames.
    fn freq(x: &[f32], rate: f32) -> f32 {
        let n = 2048;
        let (lo, hi) = ((rate / 600.0) as usize, (rate / 60.0) as usize);
        let mut est: Vec<f32> = x
            .chunks(n * 2)
            .filter(|c| c.len() == n * 2)
            .map(|c| {
                let mut best = (lo, f32::MIN);
                for lag in lo..hi {
                    let r: f32 = (0..n).map(|i| c[i] * c[i + lag]).sum();
                    if r > best.1 {
                        best = (lag, r);
                    }
                }
                rate / best.0 as f32
            })
            .collect();
        est.sort_by(|a, b| a.partial_cmp(b).unwrap());
        est[est.len() / 2]
    }

    fn run(p: VoiceParams, input: &[f32]) -> Vec<f32> {
        let mut fx = VoiceFx::new(48_000.0);
        input.iter().map(|&x| fx.sample(x, &p)).collect()
    }

    fn plain() -> VoiceParams {
        VoiceParams { pitch: 0.0, robot: false, echo: 0.0, loud: false, gain: 1.0 }
    }

    #[test]
    fn voice_effects() {
        let rate = 48_000.0;
        let tone: Vec<f32> = (0..48_000).map(|i| (i as f32 * 200.0 * std::f32::consts::TAU / rate).sin() * 0.5).collect();
        let tail = 9_600; // skip warm-up
        let f0 = freq(&tone[tail..], rate);
        for (name, semis) in [("chipmunk", 8.0f32), ("deep", -6.0), ("demon", -10.0)] {
            let out = run(VoiceParams { pitch: semis, ..plain() }, &tone);
            assert!(out.iter().all(|v| v.is_finite()));
            let f = freq(&out[tail..], rate);
            let want = f0 * 2f32.powf(semis / 12.0);
            println!("{name:<9} {semis:+} st: {f:.0} Hz (want ~{want:.0})");
            assert!((f / want - 1.0).abs() < 0.08, "{name}: {f} vs {want}");
        }
        let silence = vec![0.0f32; 4800];
        for p in [VoiceParams { pitch: 8.0, ..plain() }, VoiceParams { robot: true, ..plain() }, VoiceParams { echo: 0.8, ..plain() }, VoiceParams { loud: true, ..plain() }] {
            assert!(run(p, &silence).iter().all(|v| v.abs() < 1e-6), "silence in -> silence out");
        }
        let loud = run(VoiceParams { loud: true, ..plain() }, &tone);
        assert!(loud.iter().all(|v| v.abs() <= 1.0));
        let echo = run(VoiceParams { echo: 1.0, ..plain() }, &tone);
        assert!(echo.iter().all(|v| v.is_finite() && v.abs() < 3.0), "echo must not run away");
        println!("robot/echo/earrape: ok");
    }
}
