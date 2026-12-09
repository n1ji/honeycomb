//! Hakari (秤, "scales"): measures how a song sounds. Audio in, numbers out;
//! decoding and storing are the caller's job.

use rustfft::{FftPlanner, num_complex::Complex};

/// Goes up when the numbers change enough that songs should be measured again.
pub const VERSION: u32 = 2;

const FFT: usize = 1024;
/// Onset strength values per second.
const ENV_RATE: f32 = 200.0;
const BANDS: usize = 24;
const MIN_BPM: f32 = 60.0;
const MAX_BPM: f32 = 200.0;

/// What Hakari hears in a song. The scores run from 0 to 100.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sound {
    /// None when there's no steady beat.
    pub bpm: Option<f32>,
    /// Distortion: noisy, buzzing sound rather than clear notes.
    pub grit: f32,
    /// How hard the hits land: sudden jumps in loudness.
    pub punch: f32,
    /// How full the sound is, across pitches and over time.
    pub density: f32,
}

/// Measures `mono`, or None for silence and scraps. 30 s or more works best.
pub fn measure(mono: &[f32], rate: u32) -> Option<Sound> {
    let f = frames(mono, rate);
    let loud = f.level.iter().copied().fold(f32::MIN, f32::max);
    if f.level.len() < (8.0 * ENV_RATE) as usize || loud < -60.0 {
        return None;
    }
    // Only the parts that are playing, not fades and pauses.
    let playing: Vec<usize> = (0..f.level.len()).filter(|&i| f.level[i] > loud - 30.0).collect();
    let mut flat: Vec<f32> = playing.iter().map(|&i| f.flatness[i]).collect();
    flat.sort_by(f32::total_cmp);
    let grit = flat[flat.len() / 2];
    // Coming in after a pause isn't a hit.
    let low: Vec<f32> = f.low.iter().map(|v| v.max(loud - 30.0)).collect();
    let mut rises: Vec<f32> = (6..low.len()).map(|i| low[i] - low[i - 6..i].iter().copied().fold(f32::MAX, f32::min)).collect();
    rises.sort_by(|a, b| b.total_cmp(a));
    let top = &rises[..(rises.len() / 20).max(1)];
    let punch = top.iter().sum::<f32>() / top.len() as f32;
    let fill = playing.iter().map(|&i| f.fill[i]).sum::<f32>() / playing.len() as f32;
    let density = fill * playing.len() as f32 / f.level.len() as f32;
    let score = |v: f32, lo: f32, hi: f32| ((v - lo) / (hi - lo) * 100.0).clamp(0.0, 100.0).round();
    Some(Sound {
        bpm: tempo(&f.onsets),
        grit: score(grit, GRIT.0, GRIT.1),
        punch: score(punch, PUNCH.0, PUNCH.1),
        density: score(density, DENSITY.0, DENSITY.1),
    })
}

/// Raw values that map to 0 and 100, set from real songs: metal reaches grit
/// 0.24-0.31, acoustic and pop stay under 0.10; drum-led rap and pop rise 9-14 dB.
const GRIT: (f32, f32) = (0.03, 0.30);
const PUNCH: (f32, f32) = (3.0, 15.0);
const DENSITY: (f32, f32) = (0.3, 0.95);

/// The tempo from the onset strengths, or None when there's no steady beat.
/// Half and double tempo are easily confused (in music too).
fn tempo(env: &[f32]) -> Option<f32> {
    if env.len() < (8.0 * ENV_RATE) as usize {
        return None;
    }
    // Long enough to hold 8 beats at the slowest tempo.
    let max_lag = ((8.0 * 60.0 / MIN_BPM * ENV_RATE) as usize + 2).min(env.len() / 2);
    let power: f32 = env.iter().map(|v| v * v).sum::<f32>() / env.len() as f32;
    if power <= 1e-6 {
        return None;
    }
    let ac: Vec<f32> = (0..=max_lag)
        .map(|lag| env.iter().zip(&env[lag..]).map(|(a, b)| a * b).sum::<f32>() / ((env.len() - lag) as f32 * power))
        .collect();
    let at = |lag: f32| {
        let i = lag as usize;
        let f = lag - i as f32;
        (i + 1 < ac.len()).then(|| ac[i] * (1.0 - f) + ac[i + 1] * f)
    };
    // How well the beats line up 1, 2, 4... beats later.
    let comb = |bpm: f32, beats: &[f32]| {
        let vals: Vec<f32> = beats.iter().filter_map(|n| at(n * 60.0 / bpm * ENV_RATE)).collect();
        vals.iter().sum::<f32>() / vals.len().max(1) as f32
    };
    let score = |bpm: f32| {
        let octaves = (bpm / 120.0).log2();
        comb(bpm, &[1.0, 2.0, 3.0, 4.0]) * (-0.5 * (octaves / 0.9).powi(2)).exp()
    };
    let best = |from: f32, to: f32, step: f32, f: &dyn Fn(f32) -> f32| {
        (0..=((to - from) / step) as usize)
            .map(|i| from + i as f32 * step)
            .map(|b| (b, f(b)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    };
    let (coarse, strength) = best(MIN_BPM, MAX_BPM, 0.25, &score)?;
    if strength < 0.08 {
        return None;
    }
    // Further beats pin the tempo down more exactly.
    let (fine, _) = best(coarse * 0.985, coarse * 1.015, 0.05, &|b| comb(b, &[4.0, 8.0]))?;
    Some((fine * 10.0).round() / 10.0)
}

struct Frames {
    /// How much new sound starts at each moment: rises in loudness per band.
    onsets: Vec<f32>,
    /// Loudness in dB.
    level: Vec<f32>,
    /// Loudness below 4 kHz in dB, where kicks and snares hit.
    low: Vec<f32>,
    /// Spectral flatness from 300 Hz to 6 kHz: near 0 for clear notes, higher for noise and distortion.
    flatness: Vec<f32>,
    /// Share of the bands within 20 dB of the loudest one.
    fill: Vec<f32>,
}

fn frames(mono: &[f32], rate: u32) -> Frames {
    // 22 kHz is plenty, and keeps the cost the same for hi-res files.
    let by = (rate / 22_050).max(1) as usize;
    let x: Vec<f32> = mono.chunks_exact(by).map(|c| c.iter().sum::<f32>() / by as f32).collect();
    let rate = rate as f32 / by as f32;
    let mut out = Frames { onsets: Vec::new(), level: Vec::new(), low: Vec::new(), flatness: Vec::new(), fill: Vec::new() };
    if x.len() < FFT {
        return out;
    }
    let fft = FftPlanner::new().plan_fft_forward(FFT);
    let window: Vec<f32> = (0..FFT).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT as f32).cos()).collect();
    let bin = |hz: f32| ((hz * FFT as f32 / rate) as usize).min(FFT / 2);
    // Band edges, evenly spaced in pitch from 40 Hz to 10 kHz.
    let mut edges: Vec<usize> = Vec::with_capacity(BANDS + 1);
    for b in 0..=BANDS {
        let hz = 40.0 * (10_000.0f32 / 40.0).powf(b as f32 / BANDS as f32);
        edges.push(bin(hz).max(edges.last().map_or(1, |e| e + 1)).min(FFT / 2));
    }
    let (flat_from, flat_to, low_to) = (bin(300.0), bin(6000.0), bin(4000.0));
    let db = |e: f32| 10.0 * (e + 1e-10).log10();
    let mut buf = vec![Complex::default(); FFT];
    let mut prev: Option<[f32; BANDS]> = None;
    let mut env = Vec::new();
    let count = ((x.len() - FFT) as f32 / rate * ENV_RATE) as usize;
    for i in 0..count {
        let start = (i as f32 * rate / ENV_RATE) as usize;
        for (o, (s, w)) in buf.iter_mut().zip(x[start..start + FFT].iter().zip(&window)) {
            *o = Complex::new(s * w, 0.0);
        }
        fft.process(&mut buf);
        let power: Vec<f32> = buf[..=FFT / 2].iter().map(|c| c.norm_sqr() / FFT as f32).collect();
        let energy: [f32; BANDS] = std::array::from_fn(|b| power[edges[b]..edges[b + 1]].iter().sum());
        let bands = energy.map(|e| (1.0 + 10.0 * e * FFT as f32).ln());
        env.push(prev.map_or(0.0, |p| bands.iter().zip(p).map(|(a, b)| (a - b).max(0.0)).sum()));
        prev = Some(bands);
        out.level.push(db(power.iter().sum()));
        out.low.push(db(power[..low_to].iter().sum()));
        let mid = &power[flat_from..flat_to];
        let mean = mid.iter().sum::<f32>() / mid.len() as f32;
        let geo = (mid.iter().map(|p| (p + 1e-12).ln()).sum::<f32>() / mid.len() as f32).exp();
        out.flatness.push(if mean > 1e-10 { geo / mean } else { 0.0 });
        let top = energy.iter().copied().fold(0.0, f32::max);
        out.fill.push(energy.iter().filter(|&&e| e > 0.0 && db(e) > db(top) - 20.0).count() as f32 / BANDS as f32);
    }
    // Take away the local average, so loud passages don't drown out quiet ones.
    let half = (ENV_RATE / 2.0) as usize;
    let mut sums = vec![0.0f64];
    for v in &env {
        sums.push(sums[sums.len() - 1] + *v as f64);
    }
    out.onsets = (0..env.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half).min(env.len()));
            (env[i] - ((sums[b] - sums[a]) / (b - a) as f64) as f32).max(0.0)
        })
        .collect::<Vec<_>>()
        .windows(3)
        .map(|w| (w[0] + 2.0 * w[1] + w[2]) / 4.0)
        .collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A kick on every beat, a quieter hat in between, over a little noise.
    fn drums(bpm: f32, rate: u32, secs: f32) -> Vec<f32> {
        let mut seed = 1u32;
        let mut noise = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as f32 / u32::MAX as f32 - 0.5
        };
        (0..(rate as f32 * secs) as usize)
            .map(|i| {
                let t = i as f32 / rate as f32;
                let beat = (t * bpm / 60.0).fract() * 60.0 / bpm;
                let off = (t * bpm / 60.0 + 0.5).fract() * 60.0 / bpm;
                let n = noise();
                0.8 * (-beat * 30.0).exp() * (std::f32::consts::TAU * 60.0 * t).sin() + 0.2 * n * (-off * 80.0).exp() + 0.01 * n
            })
            .collect()
    }

    #[test]
    fn finds_the_tempo_of_a_drum_beat() {
        for (want, rate) in [(82.0, 44_100), (100.0, 48_000), (128.0, 44_100), (143.5, 96_000), (174.0, 44_100)] {
            let got = measure(&drums(want, rate, 45.0), rate).unwrap().bpm.unwrap();
            let off = [1.0, 2.0, 0.5].map(|m| (got / (want * m) - 1.0).abs()).into_iter().fold(f32::MAX, f32::min);
            assert!(off < 0.005, "{want} at {rate} Hz came out as {got}");
        }
    }

    #[test]
    fn silence_and_scraps_have_no_tempo() {
        assert_eq!(measure(&vec![0.0; 44_100 * 30], 44_100), None);
        assert_eq!(measure(&[0.1; 500], 44_100), None);
        assert_eq!(measure(&[], 44_100), None);
    }

    #[test]
    fn distortion_drums_and_fullness_are_told_apart() {
        let rate = 44_100;
        let tone = |t: f32| (std::f32::consts::TAU * 220.0 * t).sin() * 0.5;
        let clean: Vec<f32> = (0..rate * 30).map(|i| tone(i as f32 / rate as f32)).collect();
        // A power chord with a little vibrato, clipped hard like an overdriven amp.
        let chord = |t: f32| [110.0, 164.0, 221.0].iter().map(|hz| (std::f32::consts::TAU * hz * t + 0.8 * (5.0 * t).sin()).sin()).sum::<f32>();
        let dirty: Vec<f32> = (0..rate * 30).map(|i| (chord(i as f32 / rate as f32) * 4.0).clamp(-0.5, 0.5)).collect();
        let (clean, dirty, beat) = (measure(&clean, rate).unwrap(), measure(&dirty, rate).unwrap(), measure(&drums(100.0, rate, 30.0), rate).unwrap());
        assert!(dirty.grit > clean.grit + 10.0, "{dirty:?} {clean:?}");
        assert!(beat.punch > clean.punch + 30.0, "{beat:?} {clean:?}");
        assert!(dirty.density > clean.density, "{dirty:?} {clean:?}");
    }

    #[test]
    fn scores_stay_within_0_to_100_on_extremes() {
        let rate = 44_100;
        let n = rate * 20;
        let sine: Vec<f32> = (0..n).map(|i| 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / rate as f32).sin()).collect();
        let mut seed = 42u32;
        let white: Vec<f32> = (0..n)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 1.8
            })
            .collect();
        // Sharp low-frequency impulse train every 0.5 s over quiet bed.
        let impulses: Vec<f32> = (0..n)
            .map(|i| {
                let phase = i % (rate / 2);
                if phase < 400 {
                    0.95 * (std::f32::consts::TAU * 80.0 * phase as f32 / rate as f32).sin()
                } else {
                    0.002 * (std::f32::consts::TAU * 80.0 * i as f32 / rate as f32).sin()
                }
            })
            .collect();
        let square: Vec<f32> = (0..n)
            .map(|i| if (std::f32::consts::TAU * 110.0 * i as f32 / rate as f32).sin() >= 0.0 { 0.8 } else { -0.8 })
            .collect();

        let scores = [sine, white, impulses, square].map(|s| measure(&s, rate).unwrap());
        for s in scores {
            for v in [s.grit, s.punch, s.density] {
                assert!(v.is_finite() && (0.0..=100.0).contains(&v), "out of bounds: {s:?}");
            }
        }
        let [s_sine, s_white, s_imp, _s_sq] = scores;
        assert!(s_white.grit > s_sine.grit + 50.0, "white={s_white:?} sine={s_sine:?}");
        assert!(s_white.density > s_sine.density + 50.0, "white={s_white:?} sine={s_sine:?}");
        assert!(s_imp.punch > s_sine.punch + 50.0, "imp={s_imp:?} sine={s_sine:?}");
    }

    #[test]
    fn quiet_intro_and_outro_do_not_skew_grit_or_punch() {
        let rate: u32 = 44_100;
        let r = rate as usize;
        let chord = |t: f32| {
            let raw: f32 = [110.0, 164.0, 221.0]
                .iter()
                .map(|hz| (std::f32::consts::TAU * hz * t + 0.8 * (5.0 * t).sin()).sin())
                .sum();
            (raw * 4.0).clamp(-0.5, 0.5)
        };
        let full: Vec<f32> = (0..r * 35).map(|i| chord(i as f32 / rate as f32)).collect();
        let mut padded = vec![0.0f32; r * 15];
        padded.extend((0..r * 20).map(|i| chord(i as f32 / rate as f32)));
        padded.extend(vec![0.0f32; r * 15]);

        let a = measure(&full, rate).unwrap();
        let b = measure(&padded, rate).unwrap();
        assert!((a.grit - b.grit).abs() <= 5.0, "full={a:?} padded={b:?}");
        assert!((a.punch - b.punch).abs() <= 5.0, "full={a:?} padded={b:?}");
        assert!(b.density < a.density, "padded should have lower density: full={a:?} padded={b:?}");
    }

    #[test]
    fn deterministic_across_sample_rates() {
        // Pure continuous-time signal f(t): kick on every beat + clipped power chord with vibrato.
        let synth = |rate: u32| -> Vec<f32> {
            let n = rate as usize * 25;
            (0..n)
                .map(|i| {
                    let t = i as f32 / rate as f32;
                    let beat = (t * 2.0).fract() * 0.5;
                    let kick = 0.7 * (-beat * 30.0).exp() * (std::f32::consts::TAU * 60.0 * t).sin();
                    let chord: f32 = [110.0, 164.0, 221.0]
                        .iter()
                        .map(|hz| (std::f32::consts::TAU * hz * t + 0.8 * (5.0 * t).sin()).sin())
                        .sum();
                    (kick + (chord * 3.0).clamp(-0.4, 0.4)).clamp(-1.0, 1.0)
                })
                .collect()
        };
        let r44_a = measure(&synth(44_100), 44_100).unwrap();
        let r44_b = measure(&synth(44_100), 44_100).unwrap();
        assert_eq!(r44_a, r44_b, "must be deterministic");

        for rate in [48_000, 96_000] {
            let r = measure(&synth(rate), rate).unwrap();
            assert!((r.grit - r44_a.grit).abs() <= 5.0, "rate={rate}: {r:?} vs {r44_a:?}");
            assert!((r.punch - r44_a.punch).abs() <= 5.0, "rate={rate}: {r:?} vs {r44_a:?}");
            assert!((r.density - r44_a.density).abs() <= 5.0, "rate={rate}: {r:?} vs {r44_a:?}");
        }
    }
}
