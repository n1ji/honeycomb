//! Hakari (秤, "scales"): measures how a song sounds. Audio in, numbers out;
//! decoding and storing are the caller's job.

use rustfft::{FftPlanner, num_complex::Complex};

/// Goes up when the numbers change enough that songs should be measured again.
pub const VERSION: u32 = 1;

const FFT: usize = 1024;
/// Onset strength values per second.
const ENV_RATE: f32 = 200.0;
const BANDS: usize = 24;
const MIN_BPM: f32 = 60.0;
const MAX_BPM: f32 = 200.0;

/// The tempo of `mono`, or None when there's no steady beat to find. 30 s or
/// more works best. Half and double tempo are easily confused (in music too).
pub fn bpm(mono: &[f32], rate: u32) -> Option<f32> {
    let env = onsets(mono, rate);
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

/// How much new sound starts at each moment: rises in loudness per frequency band.
fn onsets(mono: &[f32], rate: u32) -> Vec<f32> {
    // 22 kHz is plenty, and keeps the cost the same for hi-res files.
    let by = (rate / 22_050).max(1) as usize;
    let x: Vec<f32> = mono.chunks_exact(by).map(|c| c.iter().sum::<f32>() / by as f32).collect();
    let rate = rate as f32 / by as f32;
    if x.len() < FFT {
        return Vec::new();
    }
    let fft = FftPlanner::new().plan_fft_forward(FFT);
    let window: Vec<f32> = (0..FFT).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / FFT as f32).cos()).collect();
    // Band edges, evenly spaced in pitch from 40 Hz to 10 kHz.
    let mut edges: Vec<usize> = Vec::with_capacity(BANDS + 1);
    for b in 0..=BANDS {
        let hz = 40.0 * (10_000.0f32 / 40.0).powf(b as f32 / BANDS as f32);
        let bin = (hz * FFT as f32 / rate) as usize;
        edges.push(bin.max(edges.last().map_or(1, |e| e + 1)).min(FFT / 2));
    }
    let mut buf = vec![Complex::default(); FFT];
    let mut prev: Option<[f32; BANDS]> = None;
    let mut env = Vec::new();
    let frames = ((x.len() - FFT) as f32 / rate * ENV_RATE) as usize;
    for i in 0..frames {
        let start = (i as f32 * rate / ENV_RATE) as usize;
        for (o, (s, w)) in buf.iter_mut().zip(x[start..start + FFT].iter().zip(&window)) {
            *o = Complex::new(s * w, 0.0);
        }
        fft.process(&mut buf);
        let bands: [f32; BANDS] = std::array::from_fn(|b| {
            let e: f32 = buf[edges[b]..edges[b + 1]].iter().map(|c| c.norm_sqr()).sum();
            (1.0 + 10.0 * e).ln()
        });
        env.push(prev.map_or(0.0, |p| bands.iter().zip(p).map(|(a, b)| (a - b).max(0.0)).sum()));
        prev = Some(bands);
    }
    // Take away the local average, so loud passages don't drown out quiet ones.
    let half = (ENV_RATE / 2.0) as usize;
    let mut sums = vec![0.0f64];
    for v in &env {
        sums.push(sums[sums.len() - 1] + *v as f64);
    }
    (0..env.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half).min(env.len()));
            (env[i] - ((sums[b] - sums[a]) / (b - a) as f64) as f32).max(0.0)
        })
        .collect::<Vec<_>>()
        .windows(3)
        .map(|w| (w[0] + 2.0 * w[1] + w[2]) / 4.0)
        .collect()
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
            let got = bpm(&drums(want, rate, 45.0), rate).unwrap();
            let off = [1.0, 2.0, 0.5].map(|m| (got / (want * m) - 1.0).abs()).into_iter().fold(f32::MAX, f32::min);
            assert!(off < 0.005, "{want} at {rate} Hz came out as {got}");
        }
    }

    #[test]
    fn silence_and_scraps_have_no_tempo() {
        assert_eq!(bpm(&vec![0.0; 44_100 * 30], 44_100), None);
        assert_eq!(bpm(&[0.1; 500], 44_100), None);
        assert_eq!(bpm(&[], 44_100), None);
    }
}
