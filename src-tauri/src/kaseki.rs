//! Kaseki, Honeycomb's audio engine: the output stream, the decoder thread
//! and the ring buffer between them. `player` drives it.
//!
//! The decoder thread opens files with symphonia, converts channels, resamples
//! with rubato when the device runs at another rate, and keeps a lock-free
//! ring buffer (rtrb) several seconds ahead. The cpal callback only copies
//! from that buffer and applies the volume, so no file I/O or decoding ever
//! happens on the real-time thread.
//!
//! Gapless playback: when a track runs out, the decoder carries straight on
//! with the next one from the plan the player sent, writing it into the same
//! buffer. It drops a `Marker` at the sample where each track starts, and the
//! player compares those with the callback's sample counter to know what's
//! playing and where.

use std::collections::VecDeque;
use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};
use rubato::{Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction};
use symphonia::core::audio::{Channels, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{CODEC_TYPE_NULL, Decoder, DecoderOptions};
use symphonia::core::errors::{Error as SymError, SeekErrorKind};
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

/// Seconds of audio the ring buffer holds.
const BUFFER_SECS: usize = 5;
/// The decoder tops the buffer up once this many seconds are free...
const REFILL_SECS: usize = 1;
/// ...checking this often while it's full.
const FULL_WAIT: Duration = Duration::from_millis(250);
/// Volume and pause changes ramp over this long, so they don't click.
const RAMP_SECS: f32 = 0.010;
/// Input frames per resampler call.
const RESAMPLE_CHUNK: usize = 1024;

pub const EQ_BANDS: usize = 10;
pub const EQ_FREQS: [f32; EQ_BANDS] = [32.0, 64.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];
pub const EQ_MIN_DB: f32 = -12.0;
pub const EQ_MAX_DB: f32 = 12.0;
/// One-octave peaking bandwidth.
const EQ_Q: f64 = std::f64::consts::SQRT_2;
/// Release time constant for the clipping-prevention peak limiter.
const LIMITER_RELEASE_SECS: f64 = 0.150;

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EqSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub preamp: f32,
    #[serde(default)]
    pub bands: [f32; EQ_BANDS],
}

impl Default for EqSettings {
    fn default() -> Self {
        EqSettings { enabled: false, preamp: 0.0, bands: [0.0; EQ_BANDS] }
    }
}

impl EqSettings {
    pub fn sanitized(mut self) -> Self {
        let clamp = |v: f32| if v.is_finite() { v.clamp(EQ_MIN_DB, EQ_MAX_DB) } else { 0.0 };
        self.preamp = clamp(self.preamp);
        for g in &mut self.bands {
            *g = clamp(*g);
        }
        self
    }

    pub fn preset_name(&self) -> Option<&'static str> {
        EQ_PRESETS.iter().find(|p| p.matches(self)).map(|p| p.name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EqPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub preamp: f32,
    pub bands: [f32; EQ_BANDS],
}

impl EqPreset {
    pub fn matches(&self, eq: &EqSettings) -> bool {
        (self.preamp - eq.preamp).abs() < 0.05
            && self.bands.iter().zip(eq.bands).all(|(&a, b)| (a - b).abs() < 0.05)
    }
}

pub const EQ_PRESETS: &[EqPreset] = &[
    EqPreset { id: "flat", name: "Flat", preamp: 0.0, bands: [0.0; EQ_BANDS] },
    EqPreset { id: "bass", name: "Bass Boost", preamp: -4.0, bands: [5.0, 4.5, 3.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] },
    EqPreset { id: "treble", name: "Treble Boost", preamp: -3.0, bands: [0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 1.5, 3.0, 4.5, 4.0] },
    EqPreset { id: "vocal", name: "Vocal", preamp: -2.0, bands: [-2.0, -1.5, -0.5, 0.5, 2.0, 3.5, 3.0, 1.5, 0.0, -0.5] },
    EqPreset { id: "rock", name: "Rock", preamp: -3.0, bands: [3.5, 2.5, 1.0, -1.0, -1.5, 0.0, 2.0, 3.5, 3.0, 2.0] },
    EqPreset { id: "acoustic", name: "Acoustic", preamp: -2.0, bands: [1.5, 2.0, 1.5, 0.5, 1.0, 1.5, 2.0, 2.5, 2.0, 1.0] },
    EqPreset { id: "electronic", name: "Electronic", preamp: -4.0, bands: [4.5, 3.5, 1.0, -1.0, -1.5, 0.0, 1.5, 3.0, 4.0, 3.5] },
    EqPreset { id: "classical", name: "Classical", preamp: -2.0, bands: [2.5, 1.5, 0.5, 0.0, -0.5, -0.5, 0.0, 1.5, 2.5, 3.0] },
    EqPreset { id: "lateNight", name: "Late Night", preamp: 0.0, bands: [-3.0, -1.5, 0.5, 1.5, 1.5, 1.0, 0.5, -0.5, -1.5, -2.5] },
];

/// Map the volume slider (0-1) to a gain. Loudness is roughly logarithmic, so
/// a cubic curve feels even across the slider where a linear one bunches all
/// the change at the bottom.
pub fn perceptual_gain(volume: f32) -> f32 {
    volume.clamp(0.0, 1.0).powi(3)
}

/// State shared between the player, the decoder and the output callback.
pub struct Shared {
    /// Samples the callback has taken from the buffer (played or discarded).
    consumed: AtomicU64,
    /// The callback drops everything before this sample (set on a flush).
    discard_until: AtomicU64,
    paused: AtomicBool,
    /// Gain as f32 bits.
    gain: AtomicU32,
    /// Raised by the stream's error callback (device gone).
    failed: AtomicBool,
    /// Even when stable, odd while writing; lets the callback read a consistent snapshot without locking.
    eq_seq: AtomicU64,
    eq_enabled: AtomicBool,
    eq_preamp: AtomicU32,
    eq_bands: [AtomicU32; EQ_BANDS],
}

impl Shared {
    fn new(gain: f32, paused: bool, eq: EqSettings) -> Self {
        let eq = eq.sanitized();
        Shared {
            consumed: AtomicU64::new(0),
            discard_until: AtomicU64::new(0),
            paused: AtomicBool::new(paused),
            gain: AtomicU32::new(gain.to_bits()),
            failed: AtomicBool::new(false),
            eq_seq: AtomicU64::new(0),
            eq_enabled: AtomicBool::new(eq.enabled),
            eq_preamp: AtomicU32::new(eq.preamp.to_bits()),
            eq_bands: std::array::from_fn(|i| AtomicU32::new(eq.bands[i].to_bits())),
        }
    }

    pub fn consumed(&self) -> u64 {
        self.consumed.load(Ordering::Acquire)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub fn set_volume(&self, volume: f32) {
        self.gain.store(perceptual_gain(volume).to_bits(), Ordering::Relaxed);
    }

    pub fn set_eq(&self, eq: EqSettings) {
        let eq = eq.sanitized();
        let seq = self.eq_seq.load(Ordering::Relaxed);
        self.eq_seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.eq_enabled.store(eq.enabled, Ordering::Relaxed);
        self.eq_preamp.store(eq.preamp.to_bits(), Ordering::Relaxed);
        for (slot, gain) in self.eq_bands.iter().zip(eq.bands) {
            slot.store(gain.to_bits(), Ordering::Relaxed);
        }
        self.eq_seq.store(seq.wrapping_add(2), Ordering::Release);
    }

    fn try_load_eq(&self, last_seq: u64) -> Option<(u64, EqSettings)> {
        let v1 = self.eq_seq.load(Ordering::Acquire);
        if v1 == last_seq || (v1 & 1) != 0 {
            return None;
        }
        let enabled = self.eq_enabled.load(Ordering::Relaxed);
        let preamp = f32::from_bits(self.eq_preamp.load(Ordering::Relaxed));
        let bands = std::array::from_fn(|i| f32::from_bits(self.eq_bands[i].load(Ordering::Relaxed)));
        fence(Ordering::Acquire);
        let v2 = self.eq_seq.load(Ordering::Relaxed);
        (v1 == v2).then_some((v1, EqSettings { enabled, preamp, bands }))
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }
}

/// Where a track (or the end of everything decoded) starts in the buffer.
#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    /// Which `Start` this belongs to; older ones are stale.
    pub epoch: u64,
    /// 0 for the started track, then 1, 2… for each one played gaplessly after it.
    pub seq: u32,
    /// Queue item, or `None` for the end: nothing more was decoded after this.
    pub uid: Option<u64>,
    /// Sample index (interleaved) in the output's buffer.
    pub at: u64,
    /// Position in the track at `at`, in seconds.
    pub start: f64,
    /// The track before this one stopped early on a read error.
    pub cut: bool,
}

pub type Markers = Arc<Mutex<Vec<Marker>>>;

#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    pub uid: u64,
    pub path: String,
    pub gain: f32,
}

pub enum DecMsg {
    /// The output (re)opened, with a fresh buffer.
    Output { prod: Producer<f32>, shared: Arc<Shared>, rate: u32, channels: usize },
    /// Drop what's buffered and play `source` from `pos`, scaled by `gain` (ReplayGain).
    Start { epoch: u64, uid: u64, source: Box<Source>, pos: f64, gain: f32 },
    /// Tracks to play after segment `base`, in order: `items[k]` is segment `base + 1 + k`.
    Plan { epoch: u64, base: u32, items: Vec<PlanItem> },
    /// Drop what's buffered and stay quiet.
    Stop,
    /// The output closed.
    Close,
}

// ---------- output ----------

pub struct Output {
    stream: cpal::Stream,
    pub shared: Arc<Shared>,
    pub rate: u32,
    pub channels: usize,
    pub device: Option<String>,
    /// Sample format the device takes ("f32", "i16"…).
    pub format: String,
    default_rate: u32,
    /// Sample-rate ranges the device offers at this channel count and format.
    rates: Vec<(u32, u32)>,
}

pub fn default_device_name() -> Option<String> {
    cpal::default_host().default_output_device().and_then(|d| d.name().ok())
}

pub fn device_exists(name: &str) -> bool {
    cpal::default_host()
        .output_devices()
        .map(|mut ds| ds.any(|d| d.name().ok().as_deref() == Some(name)))
        .unwrap_or(false)
}

impl Output {
    /// Open the system's default output, at `want_rate` if the device can run
    /// at it (so nothing has to be resampled), otherwise at its default rate.
    pub fn open(want_rate: u32, volume: f32, paused: bool, eq: EqSettings) -> Result<(Output, Producer<f32>), String> {
        let device = cpal::default_host().default_output_device().ok_or("No audio output device")?;
        let name = device.name().ok();
        let def = device.default_output_config().map_err(|e| format!("No audio output device: {e}"))?;
        let channels = def.channels();
        let format = def.sample_format();
        let rates: Vec<(u32, u32)> = device
            .supported_output_configs()
            .map(|cs| {
                cs.filter(|c| c.channels() == channels && c.sample_format() == format)
                    .map(|c| (c.min_sample_rate().0, c.max_sample_rate().0))
                    .collect()
            })
            .unwrap_or_default();
        let default_rate = def.sample_rate().0;
        let rate = pick_rate(&rates, want_rate, default_rate);

        let build = |rate: u32| {
            let shared = Arc::new(Shared::new(perceptual_gain(volume), paused, eq));
            let (prod, cons) = RingBuffer::new(rate as usize * channels as usize * BUFFER_SECS);
            let config = cpal::StreamConfig {
                channels,
                sample_rate: cpal::SampleRate(rate),
                buffer_size: cpal::BufferSize::Default,
            };
            let flag = shared.clone();
            let on_error = move |e| {
                eprintln!("kaseki: audio stream error: {e}");
                flag.failed.store(true, Ordering::SeqCst);
            };
            let s = shared.clone();
            let (ch, r) = (channels as usize, rate);
            let stream = match format {
                SampleFormat::F32 => device.build_output_stream(&config, callback::<f32>(cons, s, ch, r), on_error, None),
                SampleFormat::I16 => device.build_output_stream(&config, callback::<i16>(cons, s, ch, r), on_error, None),
                SampleFormat::I32 => device.build_output_stream(&config, callback::<i32>(cons, s, ch, r), on_error, None),
                SampleFormat::U16 => device.build_output_stream(&config, callback::<u16>(cons, s, ch, r), on_error, None),
                other => return Err(format!("Unsupported output sample format {other}")),
            }
            .map_err(|e| format!("Can't open audio output: {e}"))?;
            stream.play().map_err(|e| format!("Can't start audio output: {e}"))?;
            Ok::<_, String>((stream, shared, prod))
        };
        let (stream, shared, prod, rate) = match build(rate) {
            Ok((st, sh, p)) => (st, sh, p, rate),
            Err(e) if rate != default_rate => {
                eprintln!("kaseki: audio output: {e} at {rate} Hz, using {default_rate} Hz");
                let (st, sh, p) = build(default_rate)?;
                (st, sh, p, default_rate)
            }
            Err(e) => return Err(e),
        };
        let out = Output {
            stream,
            shared,
            rate,
            channels: channels as usize,
            device: name,
            format: format.to_string(),
            default_rate,
            rates,
        };
        Ok((out, prod))
    }

    /// Whether this output already runs at the rate `pick_rate` would choose
    /// for a file at `rate`, so it doesn't need reopening.
    pub fn suits(&self, rate: u32) -> bool {
        self.rate == pick_rate(&self.rates, rate, self.default_rate)
    }
}

/// Common sample rates, highest first.
const STANDARD_RATES: [u32; 10] = [384000, 352800, 192000, 176400, 96000, 88200, 48000, 44100, 32000, 22050];

/// The output rate for a file at `want`, given the device's supported
/// `rates` ranges: the file's own rate if the device can run at it (nothing to
/// resample); else an exact fraction or multiple of it (192k → 96k, 22.05k →
/// 44.1k); else the highest common rate up to the file's that the device
/// offers above its default; else the device's default.
fn pick_rate(rates: &[(u32, u32)], want: u32, default_rate: u32) -> u32 {
    let ok = |r: u32| rates.iter().any(|&(lo, hi)| lo <= r && r <= hi);
    if ok(want) {
        return want;
    }
    if let Some(r) = (2..=8).filter(|k| want % k == 0).map(|k| want / k).find(|&r| r >= 44100 && ok(r)) {
        return r;
    }
    if let Some(r) = (2..=8).map(|k| want * k).find(|&r| r <= 384000 && ok(r)) {
        return r;
    }
    STANDARD_RATES
        .into_iter()
        .find(|&r| r <= want && r > default_rate && ok(r))
        .unwrap_or(default_rate)
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.stream.pause();
    }
}

/// The real-time callback: copy from the buffer, apply the gain, and fill any
/// shortfall with silence. No locks, allocation or I/O.
fn callback<T: SizedSample + FromSample<f32>>(
    cons: Consumer<f32>,
    shared: Arc<Shared>,
    channels: usize,
    rate: u32,
) -> impl FnMut(&mut [T], &cpal::OutputCallbackInfo) + Send + 'static {
    let mut feeder = Feeder::new(cons, shared, channels, rate);
    move |out: &mut [T], _| feeder.fill(out)
}

/// Most channels whose last values are kept for the underrun fade.
const TAIL_CH: usize = 8;

#[derive(Clone, Copy)]
struct Coeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coeffs {
    const IDENTITY: Coeffs = Coeffs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };
    const ZERO: Coeffs = Coeffs { b0: 0.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    fn peaking(rate: f64, freq: f64, q: f64, gain_db: f64) -> Coeffs {
        if gain_db.abs() < 1e-4 || rate <= 0.0 || freq <= 0.0 || freq >= rate * 0.495 {
            return Coeffs::IDENTITY;
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * freq / rate;
        let (sin_w0, cos_w0) = w0.sin_cos();
        let alpha = sin_w0 / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        Coeffs {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha / a) / a0,
        }
    }

    fn is_identity(&self) -> bool {
        self.b0 == 1.0 && self.b1 == 0.0 && self.b2 == 0.0 && self.a1 == 0.0 && self.a2 == 0.0
    }
}

#[derive(Clone, Copy, Default)]
struct BiquadState {
    z1: f64,
    z2: f64,
}

struct Band {
    cur: Coeffs,
    target: Coeffs,
    step: Coeffs,
    smooth_left: u32,
    active: bool,
    state: [BiquadState; TAIL_CH],
}

impl Band {
    fn new() -> Self {
        Band {
            cur: Coeffs::IDENTITY,
            target: Coeffs::IDENTITY,
            step: Coeffs::ZERO,
            smooth_left: 0,
            active: false,
            state: [BiquadState::default(); TAIL_CH],
        }
    }

    fn set_immediate(&mut self, c: Coeffs) {
        self.cur = c;
        self.target = c;
        self.smooth_left = 0;
        self.active = !c.is_identity();
        if !self.active {
            self.state = [BiquadState::default(); TAIL_CH];
        }
    }

    fn set_target(&mut self, c: Coeffs, ramp_frames: u32) {
        if !self.active && c.is_identity() {
            return;
        }
        if !self.active {
            self.cur = Coeffs::IDENTITY;
            self.state = [BiquadState::default(); TAIL_CH];
            self.active = true;
        }
        self.target = c;
        let n = ramp_frames.max(1);
        let nf = n as f64;
        self.step = Coeffs {
            b0: (c.b0 - self.cur.b0) / nf,
            b1: (c.b1 - self.cur.b1) / nf,
            b2: (c.b2 - self.cur.b2) / nf,
            a1: (c.a1 - self.cur.a1) / nf,
            a2: (c.a2 - self.cur.a2) / nf,
        };
        self.smooth_left = n;
    }

    fn advance(&mut self) {
        if self.smooth_left > 0 {
            self.smooth_left -= 1;
            if self.smooth_left == 0 {
                self.cur = self.target;
                if self.target.is_identity() {
                    self.active = false;
                    self.state = [BiquadState::default(); TAIL_CH];
                }
            } else {
                self.cur.b0 += self.step.b0;
                self.cur.b1 += self.step.b1;
                self.cur.b2 += self.step.b2;
                self.cur.a1 += self.step.a1;
                self.cur.a2 += self.step.a2;
            }
        }
    }

    fn process(&mut self, ch: usize, x: f64) -> f64 {
        let st = &mut self.state[ch];
        let y = self.cur.b0 * x + st.z1;
        st.z1 = self.cur.b1 * x - self.cur.a1 * y + st.z2;
        st.z2 = self.cur.b2 * x - self.cur.a2 * y;
        // Silence decays into denormals, which are very slow on some CPUs.
        // Both at once, or the one left over starts the filter ringing again.
        if st.z1.abs() < 1e-30 && st.z2.abs() < 1e-30 {
            *st = BiquadState::default();
        }
        y
    }

    fn reset_state(&mut self) {
        self.state = [BiquadState::default(); TAIL_CH];
    }
}

fn db_to_linear(db: f32) -> f64 {
    10f64.powf(db as f64 / 20.0)
}

/// 10-band peaking equalizer with preamp and peak limiter; fixed-size, no heap allocation.
pub(crate) struct Equalizer {
    rate: f64,
    ramp_frames: u32,
    bands: [Band; EQ_BANDS],
    preamp: f64,
    target_preamp: f64,
    preamp_step: f64,
    preamp_left: u32,
    mix: f64,
    target_mix: f64,
    mix_step: f64,
    limiter: f64,
    limiter_release: f64,
}

impl Equalizer {
    pub(crate) fn new(rate: u32, settings: EqSettings) -> Self {
        let rate = rate.max(1) as f64;
        let ramp_frames = ((rate * RAMP_SECS as f64) as u32).max(1);
        let limiter_release = (-1.0 / (rate * LIMITER_RELEASE_SECS)).exp();
        let mut eq = Equalizer {
            rate,
            ramp_frames,
            bands: std::array::from_fn(|_| Band::new()),
            preamp: 1.0,
            target_preamp: 1.0,
            preamp_step: 0.0,
            preamp_left: 0,
            mix: 0.0,
            target_mix: 0.0,
            mix_step: 1.0 / ramp_frames as f64,
            limiter: 1.0,
            limiter_release,
        };
        eq.set_immediate(settings);
        eq
    }

    pub(crate) fn is_active(&self) -> bool {
        self.mix > 0.0 || self.target_mix > 0.0
    }

    pub(crate) fn set_immediate(&mut self, settings: EqSettings) {
        let s = settings.sanitized();
        let m = if s.enabled { 1.0 } else { 0.0 };
        self.mix = m;
        self.target_mix = m;
        let g = db_to_linear(s.preamp);
        self.preamp = g;
        self.target_preamp = g;
        self.preamp_left = 0;
        for i in 0..EQ_BANDS {
            let c = Coeffs::peaking(self.rate, EQ_FREQS[i] as f64, EQ_Q, s.bands[i] as f64);
            self.bands[i].set_immediate(c);
        }
        if !s.enabled {
            self.reset_state();
        }
    }

    pub(crate) fn set_target(&mut self, settings: EqSettings) {
        let s = settings.sanitized();
        let was_off = !self.is_active();
        self.target_mix = if s.enabled { 1.0 } else { 0.0 };
        let g = db_to_linear(s.preamp);
        if was_off && s.enabled {
            self.reset_state();
            self.preamp = g;
            self.target_preamp = g;
            self.preamp_left = 0;
            for i in 0..EQ_BANDS {
                let c = Coeffs::peaking(self.rate, EQ_FREQS[i] as f64, EQ_Q, s.bands[i] as f64);
                self.bands[i].set_immediate(c);
            }
            return;
        }
        self.target_preamp = g;
        let n = self.ramp_frames.max(1);
        self.preamp_step = (g - self.preamp) / n as f64;
        self.preamp_left = n;
        for i in 0..EQ_BANDS {
            let c = Coeffs::peaking(self.rate, EQ_FREQS[i] as f64, EQ_Q, s.bands[i] as f64);
            self.bands[i].set_target(c, n);
        }
    }

    pub(crate) fn reset_state(&mut self) {
        for b in &mut self.bands {
            b.reset_state();
        }
        self.limiter = 1.0;
    }

    fn snap_mix(&mut self) {
        self.mix = self.target_mix;
        self.reset_state();
    }

    pub(crate) fn process_frame(&mut self, frame: &mut [f32]) {
        if !self.is_active() {
            return;
        }
        if self.mix < self.target_mix {
            self.mix = (self.mix + self.mix_step).min(self.target_mix);
        } else if self.mix > self.target_mix {
            self.mix = (self.mix - self.mix_step).max(self.target_mix);
        }
        if self.preamp_left > 0 {
            self.preamp_left -= 1;
            if self.preamp_left == 0 {
                self.preamp = self.target_preamp;
            } else {
                self.preamp += self.preamp_step;
            }
        }
        for b in &mut self.bands {
            b.advance();
        }

        let ch = frame.len().min(TAIL_CH);
        let mut wet = [0.0f64; TAIL_CH];
        let mut peak = 0.0f64;
        for c in 0..ch {
            let mut x = frame[c] as f64;
            if !x.is_finite() {
                x = 0.0;
            }
            for b in &mut self.bands {
                if b.active {
                    x = b.process(c, x);
                }
            }
            x *= self.preamp;
            if x.is_finite() {
                peak = peak.max(x.abs());
                wet[c] = x;
            }
        }
        for &s in frame.iter().skip(ch) {
            let x = s as f64 * self.preamp;
            if x.is_finite() {
                peak = peak.max(x.abs());
            }
        }

        let needed = if peak > 1.0 { 1.0 / peak } else { 1.0 };
        if needed < self.limiter {
            self.limiter = needed;
        } else {
            self.limiter = 1.0 - (1.0 - self.limiter) * self.limiter_release;
        }

        let mix = self.mix;
        for c in 0..ch {
            let limited = (wet[c] * self.limiter).clamp(-1.0, 1.0);
            let out = if mix >= 1.0 {
                limited
            } else {
                let dry = frame[c] as f64;
                (dry + (limited - dry) * mix).clamp(-1.0, 1.0)
            };
            frame[c] = out as f32;
        }
        for s in frame.iter_mut().skip(ch) {
            let dry = *s as f64;
            let w = if dry.is_finite() { (dry * self.preamp * self.limiter).clamp(-1.0, 1.0) } else { 0.0 };
            let out = if mix >= 1.0 { w } else { (dry + (w - dry) * mix).clamp(-1.0, 1.0) };
            *s = out as f32;
        }

        if self.mix == 0.0 && self.target_mix == 0.0 {
            self.reset_state();
        }
    }

    fn scale_extra(&self, s: f32) -> f32 {
        let dry = s as f64;
        let w = if dry.is_finite() { (dry * self.preamp * self.limiter).clamp(-1.0, 1.0) } else { 0.0 };
        let out = if self.mix >= 1.0 { w } else { (dry + (w - dry) * self.mix).clamp(-1.0, 1.0) };
        out as f32
    }
}

/// The callback's state, kept apart from cpal so tests can drive it.
struct Feeder {
    cons: Consumer<f32>,
    shared: Arc<Shared>,
    channels: usize,
    consumed: u64,
    gain: f32,
    /// Gain change per frame while ramping.
    step: f32,
    /// Length of a ramp, in frames.
    ramp_frames: u32,
    /// The last frame played, so an underrun can fade it out instead of
    /// dropping straight to silence (which clicks).
    tail: [f32; TAIL_CH],
    /// Frames of that fade still to play.
    tail_left: u32,
    /// The buffer ran dry and nothing has come since.
    dry: bool,
    eq: Equalizer,
    eq_seq: u64,
}

impl Feeder {
    fn new(cons: Consumer<f32>, shared: Arc<Shared>, channels: usize, rate: u32) -> Feeder {
        let ramp_frames = ((rate as f32 * RAMP_SECS) as u32).max(1);
        let (eq_seq, eq_settings) = shared.try_load_eq(u64::MAX).unwrap_or((0, EqSettings::default()));
        Feeder {
            cons,
            shared,
            channels,
            consumed: 0,
            gain: 0.0,
            step: 1.0 / ramp_frames as f32,
            ramp_frames,
            tail: [0.0; TAIL_CH],
            tail_left: 0,
            dry: true,
            eq: Equalizer::new(rate, eq_settings),
            eq_seq,
        }
    }

    fn fill<T: SizedSample + FromSample<f32>>(&mut self, out: &mut [T]) {
        let ch = self.channels;
        let paused = self.shared.paused.load(Ordering::Relaxed);
        if let Some((seq, settings)) = self.shared.try_load_eq(self.eq_seq) {
            self.eq_seq = seq;
            if paused && self.gain == 0.0 {
                self.eq.set_immediate(settings);
            } else {
                self.eq.set_target(settings);
            }
        }
        let discard = self.shared.discard_until.load(Ordering::Acquire);
        if self.consumed < discard {
            let n = ((discard - self.consumed) as usize).min(self.cons.slots());
            if let Ok(chunk) = self.cons.read_chunk(n) {
                chunk.commit_all();
                self.consumed += n as u64;
            }
            // Fade in whatever comes after a jump.
            self.gain = 0.0;
            self.tail_left = 0;
            self.eq.snap_mix();
        }
        let target = if paused { 0.0 } else { f32::from_bits(self.shared.gain.load(Ordering::Relaxed)) };
        let mut filled = 0;
        if !(paused && self.gain == 0.0) {
            let n = out.len().min(self.cons.slots()) / ch * ch;
            if let Ok(chunk) = self.cons.read_chunk(n) {
                let (a, b) = chunk.as_slices();
                if !self.eq.is_active() {
                    for (i, (o, &s)) in out.iter_mut().zip(a.iter().chain(b)).enumerate() {
                        let c = i % ch;
                        if c == 0 {
                            let g = self.gain;
                            self.gain = if g < target { (g + self.step).min(target) } else { (g - self.step).max(target) };
                        }
                        let v = s * self.gain;
                        if c < TAIL_CH {
                            self.tail[c] = v;
                        }
                        *o = T::from_sample(v);
                    }
                } else {
                    let mut src = a.iter().chain(b).copied();
                    let mut frame = [0.0f32; TAIL_CH];
                    for out_frame in out[..n].chunks_exact_mut(ch) {
                        let g = self.gain;
                        self.gain = if g < target { (g + self.step).min(target) } else { (g - self.step).max(target) };
                        if ch <= TAIL_CH {
                            for s in &mut frame[..ch] {
                                *s = src.next().unwrap_or(0.0);
                            }
                            self.eq.process_frame(&mut frame[..ch]);
                            for c in 0..ch {
                                let v = frame[c] * self.gain;
                                self.tail[c] = v;
                                out_frame[c] = T::from_sample(v);
                            }
                        } else {
                            for s in &mut frame {
                                *s = src.next().unwrap_or(0.0);
                            }
                            self.eq.process_frame(&mut frame);
                            for c in 0..TAIL_CH {
                                let v = frame[c] * self.gain;
                                self.tail[c] = v;
                                out_frame[c] = T::from_sample(v);
                            }
                            for o in &mut out_frame[TAIL_CH..] {
                                let v = self.eq.scale_extra(src.next().unwrap_or(0.0)) * self.gain;
                                *o = T::from_sample(v);
                            }
                        }
                    }
                }
                chunk.commit_all();
                self.consumed += n as u64;
                filled = n;
            }
        }
        if filled > 0 {
            self.dry = false;
        }
        if filled < out.len() && !self.dry {
            // Ran dry while playing: fade the last frame out, and fade back in
            // when audio returns.
            self.dry = true;
            self.tail_left = self.ramp_frames;
            self.gain = 0.0;
        }
        for (i, o) in out[filled..].iter_mut().enumerate() {
            let c = i % ch;
            let v = if self.tail_left > 0 && c < TAIL_CH {
                self.tail[c] * self.tail_left as f32 / self.ramp_frames as f32
            } else {
                0.0
            };
            if c == ch - 1 && self.tail_left > 0 {
                self.tail_left -= 1;
            }
            *o = T::from_sample(v);
        }
        self.shared.consumed.store(self.consumed, Ordering::Release);
    }
}

// ---------- decoding ----------

/// What a file holds, as its container and codec describe it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    /// "FLAC", "ALAC", "MP3", "AAC", "PCM"…
    pub codec: String,
    pub lossless: bool,
    pub bits: Option<u32>,
    pub rate: Option<u32>,
    pub channels: Option<usize>,
}

/// Opens paths that aren't files on this computer, such as songs on a server:
/// `None` for paths it doesn't handle, else the audio and its file extension.
pub type Opener = fn(&str) -> Option<Result<(Box<dyn symphonia::core::io::MediaSource>, String), String>>;

static OPENER: std::sync::OnceLock<Opener> = std::sync::OnceLock::new();

pub fn set_opener(opener: Opener) {
    let _ = OPENER.set(opener);
}

fn open_media(path: &str) -> Result<(Box<dyn symphonia::core::io::MediaSource>, String), String> {
    if let Some(opened) = OPENER.get().and_then(|f| f(path)) {
        return opened;
    }
    let file = File::open(path).map_err(|e| format!("Can't open {path}: {e}"))?;
    let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default();
    Ok((Box::new(file), ext.to_ascii_lowercase()))
}

/// Read a file's codec details without decoding any of it.
pub fn probe(path: &str) -> Option<SourceInfo> {
    let (media, ext) = open_media(path).ok()?;
    let mut hint = Hint::new();
    if !ext.is_empty() {
        hint.with_extension(&ext);
    }
    let mss = MediaSourceStream::new(media, Default::default());
    catch_unwind(AssertUnwindSafe(|| {
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
            .ok()?;
        let p = &probed.format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL)?.codec_params;
        let (codec, lossless) = codec_name(p.codec);
        Some(SourceInfo {
            codec,
            lossless,
            bits: p.bits_per_sample.or(p.bits_per_coded_sample).filter(|_| lossless),
            rate: p.sample_rate,
            channels: p.channels.map(|c| c.count()),
        })
    }))
    .ok()
    .flatten()
}

/// A codec's display name, and whether it's lossless.
fn codec_name(codec: symphonia::core::codecs::CodecType) -> (String, bool) {
    use symphonia::core::codecs::*;
    let short = symphonia::default::get_codecs().get_codec(codec).map(|d| d.short_name).unwrap_or("");
    match codec {
        CODEC_TYPE_FLAC | CODEC_TYPE_ALAC | CODEC_TYPE_TTA => (short.to_ascii_uppercase(), true),
        CODEC_TYPE_WAVPACK => ("WavPack".into(), true),
        CODEC_TYPE_MONKEYS_AUDIO => ("APE".into(), true),
        CODEC_TYPE_VORBIS => ("Vorbis".into(), false),
        CODEC_TYPE_OPUS => ("Opus".into(), false),
        // A-law and mu-law squeeze samples into 8 bits, so they don't count.
        CODEC_TYPE_PCM_ALAW | CODEC_TYPE_PCM_MULAW => ("PCM".into(), false),
        _ if short.starts_with("pcm_") => ("PCM".into(), true),
        _ if short.is_empty() => ("Unknown".into(), false),
        _ => (short.to_ascii_uppercase(), false),
    }
}

/// An open, decodable audio file.
pub struct Source {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    pub rate: u32,
    /// Speaker layout of the last decoded buffer.
    layout: Channels,
    time_base: Option<TimeBase>,
    /// After a seek: drop decoded audio before this timestamp.
    skip_to: Option<u64>,
    /// A buffer decoded early (to learn the sample rate), returned first.
    first: Option<(Vec<f32>, usize, u32)>,
    sbuf: Option<(SampleBuffer<f32>, SignalSpec)>,
    /// Stopped on a read error rather than at the end of the file.
    pub(crate) cut: bool,
}

/// Decoded audio: interleaved samples, channel count, sample rate.
type Buf = (Vec<f32>, usize, u32);

impl Source {
    pub fn open(path: &str) -> Result<Source, String> {
        let (media, ext) = open_media(path)?;
        // Decoders for unusual files have been known to panic; never let that
        // take a thread down with it.
        catch_unwind(AssertUnwindSafe(|| Self::open_media(media, &ext)))
            .map_err(|_| format!("Can't decode {path}: decoder crashed"))?
            .map_err(|e| format!("Can't decode {path}: {e}"))
    }

    fn open_media(media: Box<dyn symphonia::core::io::MediaSource>, ext: &str) -> Result<Source, String> {
        let mss = MediaSourceStream::new(media, Default::default());
        let mut hint = Hint::new();
        if !ext.is_empty() {
            hint.with_extension(ext);
        }
        let opts = FormatOptions { enable_gapless: true, ..Default::default() };
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &opts, &MetadataOptions::default())
            .map_err(|e| e.to_string())?;
        let format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or("no audio track")?;
        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())
            .map_err(|e| e.to_string())?;
        let mut src = Source {
            track_id: track.id,
            rate: track.codec_params.sample_rate.unwrap_or(0),
            layout: track.codec_params.channels.unwrap_or(Channels::empty()),
            time_base: track.codec_params.time_base,
            format,
            decoder,
            skip_to: None,
            first: None,
            sbuf: None,
            cut: false,
        };
        if src.rate == 0 {
            let first = src.decode_next().ok_or("no audio")?;
            src.rate = first.2;
            src.first = Some(first);
        }
        Ok(src)
    }

    /// Seek to `secs`; returns where playback will start, or `None` when
    /// that's past the end.
    pub(crate) fn seek(&mut self, secs: f64) -> Option<f64> {
        if secs <= 0.0 {
            return Some(0.0);
        }
        self.first = None;
        let to = SeekTo::Time { time: Time::from(secs), track_id: Some(self.track_id) };
        match self.format.seek(SeekMode::Accurate, to) {
            Ok(seeked) => {
                self.decoder.reset();
                self.skip_to = Some(seeked.required_ts);
                Some(secs)
            }
            Err(SymError::SeekError(SeekErrorKind::OutOfRange)) => None,
            Err(e) => {
                // Can't seek this file: play it from the start.
                eprintln!("kaseki: seek failed: {e}");
                Some(0.0)
            }
        }
    }

    /// The speaker layout of the last decoded buffer.
    pub(crate) fn layout(&self) -> Channels {
        self.layout
    }

    /// The next decoded buffer, or `None` at the end of the file.
    pub(crate) fn decode_next(&mut self) -> Option<Buf> {
        if let Some(first) = self.first.take() {
            return Some(first);
        }
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                // A chained stream starts here (see `follow_chain`).
                Err(SymError::ResetRequired) if self.follow_chain() => continue,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return None,
                Err(e) => {
                    eprintln!("kaseki: read error: {e}");
                    self.cut = true;
                    return None;
                }
            };
            if packet.track_id() != self.track_id && !self.follow_chain() {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(_)) => continue, // a corrupt packet; skip it
                Err(_) => {
                    self.cut = true;
                    return None;
                }
            };
            let spec = *decoded.spec();
            self.layout = spec.channels;
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let ch = spec.channels.count().max(1);
            let sbuf = match &mut self.sbuf {
                Some((b, s)) if b.capacity() >= frames * ch && *s == spec => b,
                slot => &mut slot.insert((SampleBuffer::new(decoded.capacity() as u64, spec), spec)).0,
            };
            sbuf.copy_interleaved_ref(decoded);
            let mut s = sbuf.samples();

            // Encoder delay and padding: most decoders trim what the container
            // reports themselves; trim here for those that don't.
            let (trim_start, trim_end) = (packet.trim_start() as usize, packet.trim_end() as usize);
            if (trim_start > 0 || trim_end > 0) && frames as u64 == packet.block_dur() {
                let end = frames.saturating_sub(trim_end).max(trim_start.min(frames));
                s = &s[trim_start.min(frames) * ch..end * ch];
            }
            if let Some(req) = self.skip_to {
                let skip = ts_frames(self.time_base, self.rate, req.saturating_sub(packet.ts())) as usize;
                let have = s.len() / ch;
                if skip >= have {
                    continue;
                }
                s = &s[skip * ch..];
                self.skip_to = None;
            }
            if s.is_empty() {
                continue;
            }
            return Some((s.to_vec(), ch, spec.rate));
        }
    }
}

impl Source {
    /// Chained streams (Ogg files joined end to end, as some recordings and
    /// radio captures are) start over with new track ids. When the track
    /// being played is gone, carry on with the new stream's audio track
    /// instead of skipping the rest of the file.
    fn follow_chain(&mut self) -> bool {
        let tracks = self.format.tracks();
        if tracks.iter().any(|t| t.id == self.track_id) {
            return false; // another track of a multi-track file
        }
        let Some(t) = tracks.iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL) else { return false };
        let Ok(decoder) = symphonia::default::get_codecs().make(&t.codec_params, &DecoderOptions::default()) else {
            return false;
        };
        eprintln!("kaseki: chained stream continues");
        self.track_id = t.id;
        self.time_base = t.codec_params.time_base;
        self.decoder = decoder;
        self.skip_to = None;
        true
    }
}

/// Timestamp units to frames.
fn ts_frames(time_base: Option<TimeBase>, rate: u32, ts: u64) -> u64 {
    match time_base {
        Some(tb) if tb.numer > 0 && tb.denom > 0 => {
            (ts as f64 * tb.numer as f64 * rate as f64 / tb.denom as f64).round() as u64
        }
        _ => ts,
    }
}

/// For folding surround down to stereo: how much of each input channel goes
/// to the left and right outputs. Centre channels go to both and side and rear
/// channels to their own side, at -3 dB; LFE is left out, as most downmixes
/// do. Scaled so that full-scale audio on every channel can't clip.
pub(crate) fn stereo_fold(layout: Channels, in_ch: usize) -> Vec<[f32; 2]> {
    const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let left = Channels::FRONT_LEFT_CENTRE
        | Channels::FRONT_LEFT_WIDE
        | Channels::FRONT_LEFT_HIGH
        | Channels::SIDE_LEFT
        | Channels::REAR_LEFT
        | Channels::REAR_LEFT_CENTRE
        | Channels::TOP_FRONT_LEFT
        | Channels::TOP_REAR_LEFT;
    let right = Channels::FRONT_RIGHT_CENTRE
        | Channels::FRONT_RIGHT_WIDE
        | Channels::FRONT_RIGHT_HIGH
        | Channels::SIDE_RIGHT
        | Channels::REAR_RIGHT
        | Channels::REAR_RIGHT_CENTRE
        | Channels::TOP_FRONT_RIGHT
        | Channels::TOP_REAR_RIGHT;
    let mut w: Vec<[f32; 2]> = if layout.count() == in_ch {
        layout
            .iter()
            .map(|c| {
                if c == Channels::FRONT_LEFT {
                    [1.0, 0.0]
                } else if c == Channels::FRONT_RIGHT {
                    [0.0, 1.0]
                } else if c.intersects(Channels::LFE1 | Channels::LFE2) {
                    [0.0, 0.0]
                } else if left.contains(c) {
                    [H, 0.0]
                } else if right.contains(c) {
                    [0.0, H]
                } else {
                    [H, H] // centres
                }
            })
            .collect()
    } else {
        // Layout unknown: keep the first two channels as left and right.
        (0..in_ch).map(|i| [(i == 0) as u8 as f32, (i == 1) as u8 as f32]).collect()
    };
    let peak = w.iter().map(|x| x[0]).sum::<f32>().max(w.iter().map(|x| x[1]).sum());
    if peak > 1.0 {
        for x in &mut w {
            x[0] /= peak;
            x[1] /= peak;
        }
    }
    w
}

/// Copy interleaved audio from `in_ch` to `out_ch` channels. `fold` (from
/// `stereo_fold`) mixes surround down for stereo and mono outputs.
pub(crate) fn map_channels(input: &[f32], in_ch: usize, out_ch: usize, fold: &[[f32; 2]], out: &mut Vec<f32>) {
    if in_ch == out_ch {
        out.extend_from_slice(input);
    } else if in_ch == 1 {
        for &s in input {
            out.extend(std::iter::repeat_n(s, out_ch));
        }
    } else if out_ch <= 2 && fold.len() == in_ch {
        for f in input.chunks_exact(in_ch) {
            let (mut l, mut r) = (0.0, 0.0);
            for (s, w) in f.iter().zip(fold) {
                l += s * w[0];
                r += s * w[1];
            }
            if out_ch == 2 {
                out.extend([l, r]);
            } else {
                out.push((l + r) / 2.0);
            }
        }
    } else if out_ch == 1 {
        out.extend(input.chunks_exact(in_ch).map(|f| f.iter().sum::<f32>() / in_ch as f32));
    } else {
        // More channels than a stereo device but fewer than the file: keep
        // the ones that line up; drop the rest.
        for f in input.chunks_exact(in_ch) {
            out.extend((0..out_ch).map(|c| f.get(c).copied().unwrap_or(0.0)));
        }
    }
}

/// Band-limited sinc resampling with rubato, trimming its start-up delay so
/// the output lines up with the input.
pub(crate) struct Rs {
    r: SincFixedIn<f32>,
    ch: usize,
    ratio: f64,
    /// Planar input waiting for a full chunk.
    inbuf: Vec<Vec<f32>>,
    /// Output frames still to drop (the filter's delay).
    to_trim: usize,
    out_total: u64,
}

impl Rs {
    pub(crate) fn new(in_rate: u32, out_rate: u32, ch: usize) -> Result<Rs, String> {
        let params = SincInterpolationParameters {
            sinc_len: 256,
            f_cutoff: rubato::calculate_cutoff(256, WindowFunction::BlackmanHarris2),
            oversampling_factor: 256,
            interpolation: SincInterpolationType::Linear,
            window: WindowFunction::BlackmanHarris2,
        };
        let ratio = out_rate as f64 / in_rate as f64;
        let r = SincFixedIn::<f32>::new(ratio, 1.0, params, RESAMPLE_CHUNK, ch).map_err(|e| e.to_string())?;
        let to_trim = r.output_delay();
        Ok(Rs { r, ch, ratio, inbuf: vec![Vec::new(); ch], to_trim, out_total: 0 })
    }

    pub(crate) fn push(&mut self, interleaved: &[f32], out: &mut Vec<f32>) {
        for f in interleaved.chunks_exact(self.ch) {
            for (c, &s) in f.iter().enumerate() {
                self.inbuf[c].push(s);
            }
        }
        loop {
            let need = self.r.input_frames_next();
            if self.inbuf[0].len() < need {
                break;
            }
            let res = {
                let chunk: Vec<&[f32]> = self.inbuf.iter().map(|c| &c[..need]).collect();
                self.r.process(&chunk, None)
            };
            for c in &mut self.inbuf {
                c.drain(..need);
            }
            match res {
                Ok(planar) => self.emit(&planar, out),
                Err(e) => {
                    eprintln!("kaseki: resampler: {e}");
                    break;
                }
            }
        }
    }

    fn emit(&mut self, planar: &[Vec<f32>], out: &mut Vec<f32>) {
        let n = planar.first().map_or(0, |c| c.len());
        let skip = self.to_trim.min(n);
        self.to_trim -= skip;
        out.reserve((n - skip) * self.ch);
        for f in skip..n {
            for c in planar {
                out.push(c[f]);
            }
        }
        self.out_total += (n - skip) as u64;
    }

    /// Flush the filter so the output holds exactly `expected` frames in all.
    /// `out[..keep]` is already in the buffer and can't be taken back.
    pub(crate) fn finish(&mut self, expected: u64, out: &mut Vec<f32>, keep: usize) {
        if !self.inbuf[0].is_empty() {
            if let Ok(planar) = self.r.process_partial(Some(&self.inbuf), None) {
                self.emit(&planar, out);
            }
            for c in &mut self.inbuf {
                c.clear();
            }
        }
        let mut guard = 0;
        while self.out_total < expected && guard < 64 {
            match self.r.process_partial(None::<&[Vec<f32>]>, None) {
                Ok(planar) => self.emit(&planar, out),
                Err(_) => break,
            }
            guard += 1;
        }
        if self.out_total > expected {
            let extra = ((self.out_total - expected) as usize * self.ch).min(out.len().saturating_sub(keep));
            out.truncate(out.len() - extra);
            self.out_total -= (extra / self.ch) as u64;
        }
    }
}

/// Turns one run of same-format tracks into output samples.
struct Chain {
    in_rate: u32,
    in_ch: usize,
    in_layout: Channels,
    /// Surround fold-down weights (empty when not needed).
    fold: Vec<[f32; 2]>,
    out_ch: usize,
    ratio: f64,
    rs: Option<Rs>,
    /// Buffer sample index where this chain's output starts.
    base: u64,
    /// Input frames fed so far.
    in_total: u64,
    scratch: Vec<f32>,
}

impl Chain {
    fn new(in_rate: u32, in_ch: usize, in_layout: Channels, out_rate: u32, out_ch: usize, base: u64) -> Chain {
        let rs = if in_rate == out_rate {
            None
        } else {
            match Rs::new(in_rate, out_rate, out_ch) {
                Ok(rs) => Some(rs),
                Err(e) => {
                    eprintln!("kaseki: resampler: {e}");
                    None
                }
            }
        };
        let ratio = rs.as_ref().map_or(1.0, |r| r.ratio);
        let fold = if in_ch > 2 && out_ch <= 2 { stereo_fold(in_layout, in_ch) } else { Vec::new() };
        Chain { in_rate, in_ch, in_layout, fold, out_ch, ratio, rs, base, in_total: 0, scratch: Vec::new() }
    }

    fn push(&mut self, data: &[f32], out: &mut Vec<f32>) {
        self.in_total += (data.len() / self.in_ch) as u64;
        match &mut self.rs {
            None => map_channels(data, self.in_ch, self.out_ch, &self.fold, out),
            Some(rs) => {
                self.scratch.clear();
                map_channels(data, self.in_ch, self.out_ch, &self.fold, &mut self.scratch);
                rs.push(&self.scratch, out);
            }
        }
    }

    /// The buffer sample index that the next input frame will land on.
    fn at(&self) -> u64 {
        self.base + (self.in_total as f64 * self.ratio).round() as u64 * self.out_ch as u64
    }

    fn finish(&mut self, out: &mut Vec<f32>, keep: usize) {
        let expected = (self.in_total as f64 * self.ratio).round() as u64;
        if let Some(rs) = &mut self.rs {
            rs.finish(expected, out, keep);
        }
    }
}

struct Out {
    prod: Producer<f32>,
    shared: Arc<Shared>,
    rate: u32,
    channels: usize,
    /// Samples written to the buffer so far.
    written: u64,
}

struct Playing {
    source: Box<Source>,
    seq: u32,
    gain: f32,
}

/// The decoder thread's state.
pub struct Dec {
    out: Option<Out>,
    markers: Markers,
    epoch: u64,
    cur: Option<Playing>,
    chain: Option<Chain>,
    plan: (u32, Vec<PlanItem>),
    /// Output samples not yet in the buffer.
    pending: Vec<f32>,
    pending_off: usize,
    /// Decoding until the buffer is full; then waiting for room again.
    filling: bool,
    /// Sequence number of the latest marker.
    last_seq: u32,
}

pub fn spawn_decoder(markers: Markers) -> Sender<DecMsg> {
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("decoder".into())
        .spawn(move || Dec::new(markers).run(rx))
        .expect("spawn decoder thread");
    tx
}

impl Dec {
    pub fn new(markers: Markers) -> Dec {
        Dec {
            out: None,
            markers,
            epoch: 0,
            cur: None,
            chain: None,
            plan: (0, Vec::new()),
            pending: Vec::new(),
            pending_off: 0,
            filling: false,
            last_seq: 0,
        }
    }

    fn run(mut self, rx: Receiver<DecMsg>) {
        loop {
            let msg = if self.has_work() {
                match rx.try_recv() {
                    Ok(m) => Some(m),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else if self.waiting() {
                match rx.recv_timeout(FULL_WAIT) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => return,
                }
            };
            match msg {
                Some(m) => {
                    if catch_unwind(AssertUnwindSafe(|| self.handle(m))).is_err() {
                        self.halt();
                    }
                }
                None => {
                    if catch_unwind(AssertUnwindSafe(|| self.step())).is_err() {
                        eprintln!("kaseki: decoder crashed; ending the track");
                        self.cur = None;
                        self.end(true);
                    }
                }
            }
        }
    }

    fn has_audio(&self) -> bool {
        self.out.is_some() && (self.cur.is_some() || self.pending_off < self.pending.len())
    }

    fn has_work(&mut self) -> bool {
        if !self.has_audio() {
            return false;
        }
        if !self.filling {
            let out = self.out.as_ref().unwrap();
            self.filling = out.prod.slots() >= out.rate as usize * out.channels * REFILL_SECS;
        }
        self.filling
    }

    fn waiting(&self) -> bool {
        self.has_audio() && !self.filling
    }

    pub fn handle(&mut self, msg: DecMsg) {
        match msg {
            DecMsg::Output { prod, shared, rate, channels } => {
                self.out = Some(Out { prod, shared, rate, channels, written: 0 });
                self.reset();
            }
            DecMsg::Start { epoch, uid, mut source, pos, gain } => {
                self.flush();
                self.epoch = epoch;
                self.plan = (0, Vec::new());
                let Some(at) = self.out.as_ref().map(|o| o.written) else { return };
                let start = catch_unwind(AssertUnwindSafe(|| source.seek(pos))).unwrap_or(Some(0.0));
                self.mark(Marker { epoch, seq: 0, uid: Some(uid), at, start: start.unwrap_or(pos), cut: false });
                match start {
                    Some(_) => {
                        self.cur = Some(Playing { source, seq: 0, gain });
                        self.filling = true;
                    }
                    // Past the end: the track is over.
                    None => self.end(false),
                }
            }
            DecMsg::Plan { epoch, base, items } => {
                if epoch == self.epoch {
                    self.plan = (base, items);
                }
            }
            DecMsg::Stop => self.reset(),
            DecMsg::Close => {
                self.reset();
                self.out = None;
            }
        }
    }

    fn reset(&mut self) {
        self.flush();
        self.cur = None;
        self.chain = None;
        self.plan = (0, Vec::new());
    }

    /// Something went badly wrong: drop everything and wait for the next start.
    fn halt(&mut self) {
        self.reset();
    }

    /// Throw away what's buffered: the callback skips everything written so far.
    fn flush(&mut self) {
        self.pending.clear();
        self.pending_off = 0;
        self.chain = None;
        if let Some(out) = &self.out {
            out.shared.discard_until.store(out.written, Ordering::Release);
        }
        self.markers.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn mark(&mut self, m: Marker) {
        self.last_seq = m.seq;
        self.markers.lock().unwrap_or_else(|e| e.into_inner()).push(m);
    }

    /// Where the next output sample will land in the buffer.
    fn next_at(&self) -> u64 {
        let written = self.out.as_ref().map_or(0, |o| o.written);
        written + (self.pending.len() - self.pending_off) as u64
    }

    /// Write pending samples into the buffer, as many as fit.
    fn flush_pending(&mut self) {
        let Some(out) = &mut self.out else { return };
        let avail = self.pending.len() - self.pending_off;
        let n = avail.min(out.prod.slots()) / out.channels * out.channels;
        if n > 0 {
            if let Ok(mut chunk) = out.prod.write_chunk(n) {
                let (a, b) = chunk.as_mut_slices();
                let src = &self.pending[self.pending_off..self.pending_off + n];
                a.copy_from_slice(&src[..a.len()]);
                b.copy_from_slice(&src[a.len()..]);
                chunk.commit_all();
                self.pending_off += n;
                out.written += n as u64;
            }
        }
        if self.pending_off == self.pending.len() {
            self.pending.clear();
            self.pending_off = 0;
        }
    }

    /// Do one unit of work: write pending audio, or decode one more buffer.
    pub fn step(&mut self) {
        self.flush_pending();
        if self.pending_off < self.pending.len() {
            self.filling = false; // buffer full
            return;
        }
        let Some(cur) = &mut self.cur else { return };
        let Some((mut data, ch, rate)) = cur.source.decode_next() else {
            self.track_ended();
            return;
        };
        // Per track, before the resampler: a gapless join switches gain on
        // exactly the first sample of the next track.
        if cur.gain != 1.0 {
            data.iter_mut().for_each(|s| *s *= cur.gain);
        }
        let layout = cur.source.layout;
        let (out_rate, out_ch) = match &self.out {
            Some(o) => (o.rate, o.channels),
            None => return,
        };
        if self.chain.as_ref().is_some_and(|c| c.in_rate != rate || c.in_ch != ch || c.in_layout != layout) {
            // The format changed mid-file: finish the old chain, start a new one.
            self.finish_chain();
        }
        let base = self.next_at();
        let chain = self.chain.get_or_insert_with(|| Chain::new(rate, ch, layout, out_rate, out_ch, base));
        chain.push(&data, &mut self.pending);
    }

    fn finish_chain(&mut self) {
        if let Some(mut chain) = self.chain.take() {
            chain.finish(&mut self.pending, self.pending_off);
        }
    }

    /// The current track ran out: carry on gaplessly with the planned next
    /// track if its format matches, otherwise mark the end.
    fn track_ended(&mut self) {
        let Some(done) = self.cur.take() else { return };
        let cut = done.source.cut;
        let (base, items) = &self.plan;
        let next = done
            .seq
            .checked_sub(*base)
            .and_then(|k| items.get(k as usize))
            .cloned();
        if let (Some(PlanItem { uid, path, gain }), Some(chain)) = (next, &self.chain) {
            match catch_unwind(AssertUnwindSafe(|| Source::open(&path))) {
                // Same rate: gapless. Another rate ends here so the player can
                // reopen the output at the new rate instead of resampling.
                Ok(Ok(source)) if source.rate == chain.in_rate => {
                    let seq = done.seq + 1;
                    let at = chain.at();
                    self.cur = Some(Playing { source: Box::new(source), seq, gain });
                    self.mark(Marker { epoch: self.epoch, seq, uid: Some(uid), at, start: 0.0, cut });
                    return;
                }
                Ok(Err(e)) => eprintln!("kaseki: {e}"),
                _ => {}
            }
        }
        self.end(cut);
    }

    /// Nothing more to decode: flush the resampler and mark the end.
    fn end(&mut self, cut: bool) {
        let at = match &self.chain {
            Some(c) => c.at(),
            None => self.next_at(),
        };
        self.finish_chain();
        let seq = self.last_seq + 1;
        self.mark(Marker { epoch: self.epoch, seq, uid: None, at, start: 0.0, cut });
    }
}

/// Markers of `epoch` not yet taken, oldest first.
pub fn take_markers(markers: &Markers, epoch: u64, into: &mut VecDeque<Marker>) {
    let mut m = markers.lock().unwrap_or_else(|e| e.into_inner());
    into.extend(m.drain(..).filter(|m| m.epoch == epoch));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// A 16-bit stereo WAV. Left holds `f(frame)`, right its negation.
    pub(crate) fn write_wav(path: &Path, rate: u32, frames: u32, f: impl Fn(u32) -> i16) {
        let data_len = frames * 4;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&2u16.to_le_bytes()); // stereo
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 4).to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let v = f(i);
            b.extend_from_slice(&v.to_le_bytes());
            b.extend_from_slice(&(-v.max(-i16::MAX)).to_le_bytes());
        }
        std::fs::write(path, b).unwrap();
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hc-kaseki-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// Frame index encoded as a sample value, so order and gaps are visible.
    fn ramp(i: u32) -> i16 {
        (i % 30000) as i16
    }

    fn to_i16(s: f32) -> i16 {
        (s * 32768.0).round() as i16
    }

    struct Rig {
        dec: Dec,
        cons: Consumer<f32>,
        shared: Arc<Shared>,
        markers: Markers,
        got: Vec<f32>,
        seen: VecDeque<Marker>,
    }

    impl Rig {
        fn new(rate: u32, buffer_frames: usize) -> Rig {
            let markers: Markers = Default::default();
            let mut dec = Dec::new(markers.clone());
            let (prod, cons) = RingBuffer::new(buffer_frames * 2);
            let shared = Arc::new(Shared::new(1.0, false, EqSettings::default()));
            dec.handle(DecMsg::Output { prod, shared: shared.clone(), rate, channels: 2 });
            Rig { dec, cons, shared, markers, got: Vec::new(), seen: VecDeque::new() }
        }

        fn start(&mut self, epoch: u64, uid: u64, path: &Path, pos: f64) {
            let source = Box::new(Source::open(path.to_str().unwrap()).unwrap());
            self.dec.handle(DecMsg::Start { epoch, uid, source, pos, gain: 1.0 });
        }

        /// Read like the callback does, honouring flushes.
        fn read(&mut self, max: usize) -> usize {
            let discard = self.shared.discard_until.load(Ordering::Acquire);
            let mut consumed = self.shared.consumed();
            if consumed < discard {
                let n = ((discard - consumed) as usize).min(self.cons.slots());
                self.cons.read_chunk(n).unwrap().commit_all();
                consumed += n as u64;
            }
            let n = max.min(self.cons.slots());
            let chunk = self.cons.read_chunk(n).unwrap();
            let (a, b) = chunk.as_slices();
            self.got.extend_from_slice(a);
            self.got.extend_from_slice(b);
            chunk.commit_all();
            self.shared.consumed.store(consumed + n as u64, Ordering::Release);
            n
        }

        /// Run the decoder until it reports the end, draining as we go.
        fn run_to_end(&mut self, epoch: u64) {
            for _ in 0..1_000_000 {
                if self.dec.has_work() {
                    self.dec.step();
                }
                self.read(4096);
                take_markers(&self.markers, epoch, &mut self.seen);
                if self.seen.back().is_some_and(|m| m.uid.is_none()) && !self.dec.has_audio() {
                    while self.read(usize::MAX) > 0 {}
                    return;
                }
            }
            panic!("decoder never finished");
        }
    }

    #[test]
    fn plays_a_file_bit_exact() {
        let path = tmp("exact.wav");
        write_wav(&path, 44100, 44100, ramp);
        let mut rig = Rig::new(44100, 8192);
        rig.start(1, 7, &path, 0.0);
        rig.run_to_end(1);
        assert_eq!(rig.got.len(), 44100 * 2);
        for (i, f) in rig.got.chunks_exact(2).enumerate() {
            assert_eq!(to_i16(f[0]), ramp(i as u32), "frame {i}");
        }
        assert_eq!(rig.seen[0], Marker { epoch: 1, seq: 0, uid: Some(7), at: 0, start: 0.0, cut: false });
        assert_eq!(rig.seen[1].at, 44100 * 2);
    }

    #[test]
    fn stops_when_the_buffer_is_full_and_refills() {
        let path = tmp("refill.wav");
        write_wav(&path, 44100, 44100 * 3, ramp);
        // A one-second buffer; the decoder must stop at that and wait.
        let mut rig = Rig::new(44100, 44100);
        rig.start(1, 1, &path, 0.0);
        for _ in 0..10_000 {
            if !rig.dec.has_work() {
                break;
            }
            rig.dec.step();
        }
        assert!(!rig.dec.has_work(), "decoder kept going with a full buffer");
        assert!(rig.dec.waiting());
        assert_eq!(rig.cons.slots(), 44100 * 2, "buffer should be full");
        // Taking a little isn't enough to wake it; taking a second's worth is.
        rig.read(1000);
        assert!(!rig.dec.has_work());
        rig.read(44100 * 2);
        assert!(rig.dec.has_work());
        rig.run_to_end(1);
        assert_eq!(rig.got.len(), 44100 * 3 * 2);
        for (i, f) in rig.got.chunks_exact(2).enumerate() {
            assert_eq!(to_i16(f[0]), ramp(i as u32), "frame {i}");
        }
    }

    #[test]
    fn next_track_follows_without_a_gap() {
        let (a, b) = (tmp("gap-a.wav"), tmp("gap-b.wav"));
        write_wav(&a, 44100, 10000, |i| ramp(i));
        write_wav(&b, 44100, 7000, |i| ramp(i + 10000));
        let mut rig = Rig::new(44100, 4096);
        rig.start(3, 1, &a, 0.0);
        rig.dec.handle(DecMsg::Plan { epoch: 3, base: 0, items: vec![PlanItem { uid: 2, path: b.to_string_lossy().into(), gain: 1.0 }] });
        rig.run_to_end(3);
        assert_eq!(rig.got.len(), 17000 * 2);
        for (i, f) in rig.got.chunks_exact(2).enumerate() {
            assert_eq!(to_i16(f[0]), ramp(i as u32), "frame {i}");
        }
        let seen: Vec<_> = rig.seen.iter().map(|m| (m.seq, m.uid, m.at)).collect();
        assert_eq!(seen, vec![(0, Some(1), 0), (1, Some(2), 20000), (2, None, 34000)]);
    }

    /// ReplayGain switches on the first sample of the next track, not a
    /// buffer later or earlier.
    #[test]
    fn gain_changes_exactly_at_the_gapless_join() {
        let (a, b) = (tmp("rg-a.wav"), tmp("rg-b.wav"));
        write_wav(&a, 44100, 10000, |_| 8000);
        write_wav(&b, 44100, 7000, |_| 8000);
        let mut rig = Rig::new(44100, 4096);
        let source = Box::new(Source::open(a.to_str().unwrap()).unwrap());
        rig.dec.handle(DecMsg::Start { epoch: 1, uid: 1, source, pos: 0.0, gain: 1.0 });
        rig.dec.handle(DecMsg::Plan { epoch: 1, base: 0, items: vec![PlanItem { uid: 2, path: b.to_string_lossy().into(), gain: 0.5 }] });
        rig.run_to_end(1);
        assert_eq!(rig.got.len(), 17000 * 2);
        for (i, f) in rig.got.chunks_exact(2).enumerate() {
            assert_eq!(to_i16(f[0]), if i < 10000 { 8000 } else { 4000 }, "frame {i}");
        }
    }

    #[test]
    fn a_stale_plan_is_ignored() {
        let (a, b) = (tmp("stale-a.wav"), tmp("stale-b.wav"));
        write_wav(&a, 44100, 1000, ramp);
        write_wav(&b, 44100, 1000, ramp);
        let mut rig = Rig::new(44100, 4096);
        rig.start(5, 1, &a, 0.0);
        rig.dec.handle(DecMsg::Plan { epoch: 4, base: 0, items: vec![PlanItem { uid: 2, path: b.to_string_lossy().into(), gain: 1.0 }] });
        rig.run_to_end(5);
        assert_eq!(rig.got.len(), 2000);
        assert_eq!(rig.seen.len(), 2);
    }

    #[test]
    fn seeks_to_the_exact_frame() {
        let path = tmp("seek.wav");
        write_wav(&path, 44100, 44100 * 2, ramp);
        let mut rig = Rig::new(44100, 8192);
        rig.start(1, 1, &path, 0.0);
        for _ in 0..20 {
            rig.dec.step();
            rig.read(512);
        }
        assert!(!rig.got.is_empty());
        // Seek while audio is buffered: the old audio must be dropped.
        rig.got.clear();
        rig.start(2, 1, &path, 0.5);
        rig.run_to_end(2);
        assert_eq!(rig.seen[0].start, 0.5);
        assert_eq!(rig.got.len(), (44100 * 2 - 22050) * 2);
        assert_eq!(to_i16(rig.got[0]), ramp(22050));
        assert_eq!(to_i16(rig.got[rig.got.len() - 2]), ramp(44100 * 2 - 1));
    }

    /// Least-squares fit of a sine at `freq`: (amplitude, RMS of what's left).
    /// Independent of any constant delay the filter adds.
    fn fit_sine(x: &[f64], freq: f64, rate: f64) -> (f64, f64) {
        let w = freq * std::f64::consts::TAU / rate;
        let (mut ss, mut sc, mut cc, mut xs, mut xc) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (i, &v) in x.iter().enumerate() {
            let (s, c) = (i as f64 * w).sin_cos();
            ss += s * s;
            sc += s * c;
            cc += c * c;
            xs += v * s;
            xc += v * c;
        }
        let det = ss * cc - sc * sc;
        let (a, b) = ((xs * cc - xc * sc) / det, (xc * ss - xs * sc) / det);
        let res: f64 = x
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let (s, c) = (i as f64 * w).sin_cos();
                (v - a * s - b * c).powi(2)
            })
            .sum();
        ((a * a + b * b).sqrt(), (res / x.len() as f64).sqrt())
    }

    fn resample_tone(name: &str, freq: f64, from: u32, to: u32) -> Rig {
        let path = tmp(name);
        let tone = move |i: u32| ((i as f64 * freq * std::f64::consts::TAU / from as f64).sin() * 16000.0) as i16;
        write_wav(&path, from, from, tone);
        let mut rig = Rig::new(to, 8192);
        rig.start(1, 1, &path, 0.0);
        rig.run_to_end(1);
        rig
    }

    #[test]
    fn seeking_past_the_end_ends_the_track() {
        let path = tmp("past.wav");
        write_wav(&path, 44100, 44100, ramp);
        let mut rig = Rig::new(44100, 8192);
        rig.start(1, 1, &path, 5.0);
        rig.run_to_end(1);
        assert!(rig.got.is_empty());
        let seen: Vec<_> = rig.seen.iter().map(|m| (m.uid, m.at)).collect();
        assert_eq!(seen, vec![(Some(1), 0), (None, 0)]);
    }

    #[test]
    fn resamples_with_a_clean_band_limited_filter() {
        // A 15 kHz tone from 44.1 to 48 kHz. Linear interpolation (what rodio
        // did) leaves about 10% of the signal as error here.
        let rig = resample_tone("rs-up.wav", 15000.0, 44100, 48000);
        // Exactly one second at the new rate, and the end marker agrees.
        assert_eq!(rig.got.len(), 48000 * 2);
        assert_eq!(rig.seen.back().unwrap().at, 48000 * 2);
        let left: Vec<f64> = rig.got.chunks_exact(2).map(|f| f[0] as f64).collect();
        assert!(left.iter().all(|s| s.is_finite()));
        let (amp, residual) = fit_sine(&left[2000..46000], 15000.0, 48000.0);
        let want = 16000.0 / 32768.0;
        assert!((amp - want).abs() < want * 0.01, "amplitude {amp}");
        assert!(residual < want * 0.002, "residual {residual}");
    }

    #[test]
    fn downsampling_filters_what_no_longer_fits() {
        // 23 kHz can't exist at 44.1 kHz. Without a filter it would fold back
        // as a loud 21.1 kHz tone; it must come out as near silence.
        let rig = resample_tone("rs-down.wav", 23000.0, 48000, 44100);
        assert_eq!(rig.got.len(), 44100 * 2);
        let left: Vec<f64> = rig.got.chunks_exact(2).map(|f| f[0] as f64).skip(2000).take(40000).collect();
        let rms = (left.iter().map(|s| s * s).sum::<f64>() / left.len() as f64).sqrt();
        assert!(rms < 16000.0 / 32768.0 * 0.001, "rms {rms}");
    }

    #[test]
    fn resampled_tracks_stay_gapless() {
        let (a, b) = (tmp("rsgap-a.wav"), tmp("rsgap-b.wav"));
        write_wav(&a, 44100, 30000, |_| 8000);
        write_wav(&b, 44100, 20000, |_| 8000);
        let mut rig = Rig::new(48000, 8192);
        rig.start(1, 1, &a, 0.0);
        rig.dec.handle(DecMsg::Plan { epoch: 1, base: 0, items: vec![PlanItem { uid: 2, path: b.to_string_lossy().into(), gain: 1.0 }] });
        rig.run_to_end(1);
        let expected = (50000.0f64 * 48000.0 / 44100.0).round() as usize;
        assert_eq!(rig.got.len(), expected * 2);
        let b_at = rig.seen[1].at as usize;
        assert_eq!(b_at, (30000.0f64 * 48000.0 / 44100.0).round() as usize * 2);
        // A steady level across the boundary: no dip where the tracks meet.
        let lvl = 8000.0 / 32768.0;
        for f in rig.got[b_at - 2000..b_at + 2000].chunks_exact(2) {
            assert!((f[0] - lvl).abs() < 1e-3, "{}", f[0]);
        }
    }

    #[test]
    fn a_different_rate_ends_instead_of_joining() {
        let (a, b) = (tmp("rate-a.wav"), tmp("rate-b.wav"));
        write_wav(&a, 44100, 1000, ramp);
        write_wav(&b, 48000, 1000, ramp);
        let mut rig = Rig::new(44100, 4096);
        rig.start(1, 1, &a, 0.0);
        rig.dec.handle(DecMsg::Plan { epoch: 1, base: 0, items: vec![PlanItem { uid: 2, path: b.to_string_lossy().into(), gain: 1.0 }] });
        rig.run_to_end(1);
        let seen: Vec<_> = rig.seen.iter().map(|m| m.uid).collect();
        assert_eq!(seen, vec![Some(1), None]);
    }

    /// Decode, seek and join every file in a folder of real encoded audio:
    /// `HONEYCOMB_AUDIO_DIR=… cargo test real_formats -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_formats() {
        let dir = std::env::var("HONEYCOMB_AUDIO_DIR").expect("set HONEYCOMB_AUDIO_DIR");
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        for f in &files {
            let src = Source::open(f.to_str().unwrap()).unwrap();
            let rate = src.rate;
            let mut rig = Rig::new(48000, 48000);
            rig.start(1, 1, f, 0.0);
            rig.run_to_end(1);
            let whole = rig.got.len() as f64 / 2.0 / 48000.0;
            let mut rig = Rig::new(48000, 48000);
            rig.start(1, 1, f, 10.0);
            rig.run_to_end(1);
            let after_seek = rig.got.len() as f64 / 2.0 / 48000.0;
            println!("{}: {rate} Hz, {whole:.3} s, {after_seek:.3} s after seeking to 10 s", f.display());
            assert!((whole - after_seek - 10.0).abs() < 0.1);
        }
        // All of them back to back, gaplessly where the rates match.
        let mut rig = Rig::new(44100, 44100);
        rig.start(1, 0, &files[0], 0.0);
        let items = files[1..].iter().enumerate().map(|(i, f)| PlanItem { uid: i as u64 + 1, path: f.to_string_lossy().into(), gain: 1.0 }).collect();
        rig.dec.handle(DecMsg::Plan { epoch: 1, base: 0, items });
        rig.run_to_end(1);
        println!("chain: {:?}", rig.seen.iter().map(|m| (m.uid, m.at)).collect::<Vec<_>>());
    }

    #[test]
    fn volume_curve_is_cubic() {
        assert_eq!(perceptual_gain(1.0), 1.0);
        assert_eq!(perceptual_gain(0.0), 0.0);
        assert!((perceptual_gain(0.5) - 0.125).abs() < 1e-6);
        assert_eq!(perceptual_gain(2.0), 1.0);
    }

    #[test]
    fn maps_channels() {
        let mut out = Vec::new();
        map_channels(&[0.5, 0.25], 1, 2, &[], &mut out);
        assert_eq!(out, vec![0.5, 0.5, 0.25, 0.25]);
        out.clear();
        map_channels(&[0.5, 0.25], 2, 1, &[], &mut out);
        assert_eq!(out, vec![0.375]);
    }

    fn surround_51() -> Channels {
        Channels::FRONT_LEFT
            | Channels::FRONT_RIGHT
            | Channels::FRONT_CENTRE
            | Channels::LFE1
            | Channels::SIDE_LEFT
            | Channels::SIDE_RIGHT
    }

    #[test]
    fn surround_folds_down_with_the_centre_in_both_sides() {
        let fold = stereo_fold(surround_51(), 6);
        let mut out = Vec::new();
        // Only the centre channel (vocals, usually) has sound.
        map_channels(&[0.0, 0.0, 0.8, 0.0, 0.0, 0.0], 6, 2, &fold, &mut out);
        assert!(out[0] > 0.2 && (out[0] - out[1]).abs() < 1e-6, "{out:?}");
        // Left-side channels stay on the left; LFE is left out.
        out.clear();
        map_channels(&[0.5, 0.0, 0.0, 0.9, 0.5, 0.0], 6, 2, &fold, &mut out);
        assert!(out[0] > 0.0 && out[1] == 0.0, "{out:?}");
        // Every channel at full scale still can't clip.
        out.clear();
        map_channels(&[1.0; 6], 6, 2, &fold, &mut out);
        assert!(out.iter().all(|&s| s <= 1.0 + 1e-6), "{out:?}");
        // Mono output gets the same fold, averaged.
        out.clear();
        map_channels(&[0.0, 0.0, 0.8, 0.0, 0.0, 0.0], 6, 1, &fold, &mut out);
        assert!(out[0] > 0.2);
    }

    #[test]
    fn unknown_surround_layout_keeps_front_left_and_right() {
        let fold = stereo_fold(Channels::empty(), 6);
        let mut out = Vec::new();
        map_channels(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 6, 2, &fold, &mut out);
        assert_eq!(out, vec![1.0, 2.0]);
    }

    #[test]
    fn picks_the_best_output_rate() {
        // A built-in output offering 44.1/48/88.2/96 kHz, default 48 kHz.
        let jack = [(44100, 44100), (48000, 48000), (88200, 88200), (96000, 96000)];
        assert_eq!(pick_rate(&jack, 44100, 48000), 44100);
        assert_eq!(pick_rate(&jack, 192000, 48000), 96000);
        assert_eq!(pick_rate(&jack, 176400, 48000), 88200);
        assert_eq!(pick_rate(&jack, 22050, 48000), 44100);
        // Nothing related: the highest common rate up to the file's.
        let fixed = [(44100, 44100), (48000, 48000), (96000, 96000)];
        assert_eq!(pick_rate(&fixed, 50000, 44100), 48000);
        // A device with a continuous range just runs at the file's rate.
        assert_eq!(pick_rate(&[(8000, 192000)], 50000, 48000), 50000);
        // Bluetooth headphones that only do 48 kHz.
        assert_eq!(pick_rate(&[(48000, 48000)], 192000, 48000), 48000);
        assert_eq!(pick_rate(&[], 44100, 48000), 48000);
    }

    fn feeder(rate: u32, cap: usize) -> (Feeder, Producer<f32>, Arc<Shared>) {
        let (prod, cons) = RingBuffer::new(cap);
        let shared = Arc::new(Shared::new(1.0, false, EqSettings::default()));
        (Feeder::new(cons, shared.clone(), 2, rate), prod, shared)
    }

    #[test]
    fn an_underrun_fades_out_instead_of_clicking() {
        let (mut f, mut prod, _) = feeder(1000, 4096);
        // 100 frames of a steady 0.5, enough to finish the 10-frame fade-in.
        for _ in 0..200 {
            prod.push(0.5).unwrap();
        }
        let mut out = vec![0f32; 240]; // asks for 120 frames: 20 more than there are
        f.fill(&mut out);
        assert!((out[198] - 0.5).abs() < 1e-6, "last real frame {}", out[198]);
        // The shortfall ramps down from the last value, then stays silent.
        let after: Vec<f32> = out[200..].chunks_exact(2).map(|c| c[0]).collect();
        assert!(after[0] > 0.4, "first faded frame {}", after[0]);
        assert!(after.windows(2).all(|w| w[1] <= w[0]), "{after:?}");
        assert_eq!(*after.last().unwrap(), 0.0);
        // When audio returns it fades back in rather than jumping.
        for _ in 0..200 {
            prod.push(0.5).unwrap();
        }
        let mut out = vec![0f32; 200];
        f.fill(&mut out);
        assert!(out[0] < 0.1, "should fade back in, got {}", out[0]);
        assert!((out[198] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_pause_does_not_count_as_an_underrun() {
        let (mut f, mut prod, shared) = feeder(1000, 4096);
        for _ in 0..400 {
            prod.push(0.5).unwrap();
        }
        let mut out = vec![0f32; 100];
        f.fill(&mut out);
        shared.set_paused(true);
        let mut out = vec![0f32; 100];
        f.fill(&mut out); // ramps down over 10 frames, then silence
        let mut out = vec![0f32; 100];
        f.fill(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        assert!(prod.slots() < 4096, "paused audio stays buffered");
    }

    #[test]
    fn probe_reads_codec_bits_and_rate() {
        let make = |name: &str, args: &[&str]| {
            let path = tmp(name);
            let ok = std::process::Command::new("ffmpeg")
                .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=96000:duration=1"])
                .args(args)
                .arg(&path)
                .status()
                .is_ok_and(|s| s.success());
            ok.then(|| path.to_string_lossy().into_owned())
        };
        let Some(flac) = make("probe24.flac", &["-c:a", "flac", "-sample_fmt", "s32", "-bits_per_raw_sample", "24"]) else {
            eprintln!("ffmpeg not available; skipping");
            return;
        };
        let info = probe(&flac).unwrap();
        assert_eq!(
            info,
            SourceInfo { codec: "FLAC".into(), lossless: true, bits: Some(24), rate: Some(96000), channels: Some(1) }
        );
        let mp3 = make("probe.mp3", &["-ar", "44100", "-c:a", "libmp3lame", "-b:a", "192k"]).unwrap();
        let info = probe(&mp3).unwrap();
        assert_eq!((info.codec.as_str(), info.lossless, info.bits, info.rate), ("MP3", false, None, Some(44100)));
        assert_eq!(probe("/no/such/file.flac"), None);
    }

    #[test]
    fn a_surround_file_keeps_its_centre_channel_in_stereo() {
        // A 5.1 FLAC with a tone only in the centre channel.
        let path = tmp("centre51.flac");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=1"])
            .args(["-af", "pan=5.1|FC=c0", "-c:a", "flac"])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("ffmpeg not available; skipping");
            return;
        }
        let mut rig = Rig::new(48000, 48000);
        rig.start(1, 1, &path, 0.0);
        rig.run_to_end(1);
        let peak = |c: usize| rig.got.chunks_exact(2).map(|f| f[c].abs()).fold(0.0f32, f32::max);
        // ffmpeg's tone peaks at 1/8; the centre goes to each side at -3 dB,
        // scaled by 1 / (1 + 2 × 0.707) so a full 5.1 mix can't clip.
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let want = 0.125 * h / (1.0 + 2.0 * h);
        for c in 0..2 {
            assert!((peak(c) - want).abs() < 0.002, "channel {c}: {} (want {want})", peak(c));
        }
    }

    /// A one-second Ogg Vorbis file from ffmpeg, or `None` when ffmpeg isn't installed.
    fn ogg(name: &str, freq: u32) -> Option<PathBuf> {
        let path = tmp(name);
        let ok = std::process::Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error", "-f", "lavfi", "-i"])
            .arg(format!("sine=frequency={freq}:sample_rate=44100:duration=1"))
            // ffmpeg's built-in Vorbis encoder (builds without libvorbis have only this one).
            .args(["-ac", "2", "-c:a", "vorbis", "-strict", "-2"])
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        ok.then_some(path)
    }

    #[test]
    fn chained_ogg_streams_play_to_the_end() {
        let (Some(a), Some(b)) = (ogg("chain-a.ogg", 440), ogg("chain-b.ogg", 880)) else {
            eprintln!("ffmpeg not available; skipping");
            return;
        };
        let joined = tmp("chained.ogg");
        let mut bytes = std::fs::read(&a).unwrap();
        bytes.extend(std::fs::read(&b).unwrap());
        std::fs::write(&joined, bytes).unwrap();
        let mut rig = Rig::new(44100, 44100);
        rig.start(1, 1, &joined, 0.0);
        rig.run_to_end(1);
        let secs = rig.got.len() as f64 / 2.0 / 44100.0;
        assert!((secs - 2.0).abs() < 0.05, "played {secs:.3} s of 2 s");
    }

    /// Serves each file under `/<name>` in small, slow pieces.
    fn slow_server(dir: PathBuf) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let Ok(mut s) = s else { continue };
                let dir = dir.clone();
                std::thread::spawn(move || {
                    let mut req = [0u8; 1024];
                    let n = s.read(&mut req).unwrap_or(0);
                    let line = String::from_utf8_lossy(&req[..n]).to_string();
                    let name = line.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
                    let body = std::fs::read(dir.join(&name)).unwrap_or_default();
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\r\n", body.len());
                    // "cut…" files drop the connection halfway, like a server going away.
                    let sent = if name.starts_with("cut") { body.len() / 2 } else { body.len() };
                    for piece in body[..sent].chunks(4096) {
                        let _ = s.write_all(piece);
                        std::thread::sleep(Duration::from_millis(2));
                    }
                });
            }
        });
        url
    }

    fn stream_opener(path: &str) -> Option<Result<(Box<dyn symphonia::core::io::MediaSource>, String), String>> {
        let url = path.strip_prefix("teststream:")?.to_string();
        let name = url.rsplit('/').next().unwrap_or("x").to_string();
        let cache = tmp(&format!("cache-{name}"));
        let _ = std::fs::remove_file(&cache);
        Some(match crate::stream::open(&cache, || ureq::get(&url)) {
            Ok(crate::stream::Opened::Stream(r)) => Ok((Box::new(r) as Box<dyn symphonia::core::io::MediaSource>, "wav".into())),
            Ok(crate::stream::Opened::File(f)) => Ok((Box::new(f) as Box<dyn symphonia::core::io::MediaSource>, "wav".into())),
            Err(e) => Err(e.to_string()),
        })
    }

    #[test]
    fn streamed_tracks_stay_gapless() {
        let dir = tmp("streamed");
        std::fs::create_dir_all(&dir).unwrap();
        write_wav(&dir.join("sa.wav"), 44100, 30000, |i| ramp(i));
        write_wav(&dir.join("sb.wav"), 44100, 21000, |i| ramp(i + 30000));
        let url = slow_server(dir);
        set_opener(stream_opener);
        let mut rig = Rig::new(44100, 4096);
        let source = Box::new(Source::open(&format!("teststream:{url}/sa.wav")).unwrap());
        rig.dec.handle(DecMsg::Start { epoch: 1, uid: 1, source, pos: 0.0, gain: 1.0 });
        rig.dec.handle(DecMsg::Plan { epoch: 1, base: 0, items: vec![PlanItem { uid: 2, path: format!("teststream:{url}/sb.wav"), gain: 1.0 }] });
        rig.run_to_end(1);
        assert_eq!(rig.got.len(), 51000 * 2);
        for (i, f) in rig.got.chunks_exact(2).enumerate() {
            assert_eq!(to_i16(f[0]), ramp(i as u32), "frame {i}");
        }
    }

    /// A stream that breaks off is marked cut, so the player doesn't count it
    /// as played; one that ends normally isn't.
    #[test]
    fn a_broken_stream_is_marked_cut() {
        let dir = tmp("cutstream");
        std::fs::create_dir_all(&dir).unwrap();
        write_wav(&dir.join("cut.wav"), 44100, 40000, |i| ramp(i));
        write_wav(&dir.join("whole.wav"), 44100, 20000, |i| ramp(i));
        let url = slow_server(dir);
        set_opener(stream_opener);
        for (name, cut) in [("cut.wav", true), ("whole.wav", false)] {
            let mut rig = Rig::new(44100, 4096);
            let source = Box::new(Source::open(&format!("teststream:{url}/{name}")).unwrap());
            rig.dec.handle(DecMsg::Start { epoch: 1, uid: 1, source, pos: 0.0, gain: 1.0 });
            rig.run_to_end(1);
            assert_eq!(rig.seen.back().map(|m| m.cut), Some(cut), "{name}");
        }
    }

    #[test]
    fn eq_off_is_bit_exact() {
        let disabled = EqSettings { enabled: false, preamp: 6.0, bands: [12.0; EQ_BANDS] };
        let mut eq = Equalizer::new(44100, disabled);
        assert!(!eq.is_active());
        let samples = [0.0f32, -0.0, 0.1234567, -0.8765432, 0.9999999, -1.0, 1.0, 1.05];
        for pair in samples.chunks_exact(2) {
            let mut frame = [pair[0], pair[1]];
            eq.process_frame(&mut frame);
            assert_eq!(frame[0].to_bits(), pair[0].to_bits());
            assert_eq!(frame[1].to_bits(), pair[1].to_bits());
        }

        let (prod, cons) = RingBuffer::new(4096);
        let shared = Arc::new(Shared::new(1.0, false, disabled));
        let mut f = Feeder::new(cons, shared, 2, 1000);
        let mut prod = prod;
        for _ in 0..40 {
            prod.push(0.1234567).unwrap();
            prod.push(-0.8765432).unwrap();
        }
        let mut out = vec![0f32; 80];
        f.fill(&mut out);
        for frame in out[40..].chunks_exact(2) {
            assert_eq!(frame[0].to_bits(), 0.1234567f32.to_bits());
            assert_eq!(frame[1].to_bits(), (-0.8765432f32).to_bits());
        }
    }

    fn measure_eq_db(rate: u32, settings: EqSettings, freq: f64, amp: f64) -> (f64, f64) {
        let mut eq = Equalizer::new(rate, settings);
        let len = rate as usize / 2;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let s = ((i as f64 * freq * std::f64::consts::TAU / rate as f64).sin() * amp) as f32;
            let mut frame = [s, 0.0];
            eq.process_frame(&mut frame);
            assert_eq!(frame[1], 0.0, "channels should stay independent");
            out.push(frame[0] as f64);
        }
        let (got_amp, residual) = fit_sine(&out[len / 2..], freq, rate as f64);
        (20.0 * (got_amp / amp).log10(), residual)
    }

    #[test]
    fn eq_bands_boost_and_cut_at_center_frequencies() {
        for &(idx, freq) in &[(0, 32.0), (1, 64.0), (3, 250.0), (5, 1000.0), (7, 4000.0), (9, 16000.0)] {
            for gain_db in [6.0f32, -6.0f32] {
                let mut bands = [0.0; EQ_BANDS];
                bands[idx] = gain_db;
                let settings = EqSettings { enabled: true, preamp: 0.0, bands };
                let (measured, residual) = measure_eq_db(44100, settings, freq, 0.25);
                assert!((measured - gain_db as f64).abs() < 0.15, "band {idx} ({freq} Hz) at {gain_db} dB: got {measured:.3} dB");
                assert!(residual < 1e-3, "band {idx} ({freq} Hz) residual {residual}");
            }
        }
        // Boosting 1 kHz should barely affect 64 Hz.
        let mut bands = [0.0; EQ_BANDS];
        bands[5] = 6.0;
        let (off_db, _) = measure_eq_db(44100, EqSettings { enabled: true, preamp: 0.0, bands }, 64.0, 0.25);
        assert!(off_db.abs() < 0.25, "1 kHz boost moved 64 Hz by {off_db:.3} dB");
    }

    #[test]
    fn eq_preamp_and_flat_response() {
        let mut flat = Equalizer::new(44100, EqSettings { enabled: true, preamp: 0.0, bands: [0.0; EQ_BANDS] });
        let mut frame = [0.25f32, -0.5];
        flat.process_frame(&mut frame);
        assert!((frame[0] - 0.25).abs() < 1e-6);
        assert!((frame[1] + 0.5).abs() < 1e-6);

        let mut cut = Equalizer::new(44100, EqSettings { enabled: true, preamp: -6.0, bands: [0.0; EQ_BANDS] });
        let want_cut = 10f32.powf(-6.0 / 20.0);
        let mut frame = [0.8f32, -0.4];
        cut.process_frame(&mut frame);
        assert!((frame[0] - 0.8 * want_cut).abs() < 1e-5);
        assert!((frame[1] + 0.4 * want_cut).abs() < 1e-5);

        let mut boost = Equalizer::new(44100, EqSettings { enabled: true, preamp: 6.0, bands: [0.0; EQ_BANDS] });
        let want_boost = 10f32.powf(6.0 / 20.0);
        let mut frame = [0.2f32, -0.3];
        boost.process_frame(&mut frame);
        assert!((frame[0] - 0.2 * want_boost).abs() < 1e-5);
        assert!((frame[1] + 0.3 * want_boost).abs() < 1e-5);
    }

    #[test]
    fn eq_prevents_clipping() {
        let mut bands = [0.0; EQ_BANDS];
        bands[5] = 12.0;
        let mut eq = Equalizer::new(44100, EqSettings { enabled: true, preamp: 12.0, bands });
        let mut max_out = 0.0f32;
        for i in 0..4410 {
            let s = ((i as f64 * 1000.0 * std::f64::consts::TAU / 44100.0).sin() * 0.9) as f32;
            let mut frame = [s, -s];
            eq.process_frame(&mut frame);
            for sample in frame {
                assert!(sample.is_finite() && sample.abs() <= 1.0, "clipped: {sample}");
                max_out = max_out.max(sample.abs());
            }
        }
        assert!(max_out > 0.9, "limiter over-attenuated signal: {max_out}");

        let mut eq = Equalizer::new(44100, EqSettings { enabled: true, preamp: 12.0, bands: [0.0; EQ_BANDS] });
        let mut spike = [0.95f32, -0.95];
        eq.process_frame(&mut spike);
        assert!(spike[0].abs() <= 1.0 && spike[1].abs() <= 1.0);
    }

    #[test]
    fn eq_low_rate_sanitization_and_presets() {
        // At 22.05 kHz, the 16 kHz band is above Nyquist and must stay stable.
        let mut eq = Equalizer::new(22050, EqSettings { enabled: true, preamp: 12.0, bands: [12.0; EQ_BANDS] });
        for i in 0..2000 {
            let s = ((i as f64 * 440.0 * std::f64::consts::TAU / 22050.0).sin() * 0.5) as f32;
            let mut frame = [s, s];
            eq.process_frame(&mut frame);
            assert!(frame.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
        }

        let clean = EqSettings {
            enabled: true,
            preamp: 50.0,
            bands: [-50.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 3.5, 0.0, 0.0, 0.0, 0.0, 12.0],
        }
        .sanitized();
        assert_eq!(clean.preamp, EQ_MAX_DB);
        assert_eq!(clean.bands[0], EQ_MIN_DB);
        assert_eq!(clean.bands[1], 0.0);
        assert_eq!(clean.bands[2], 0.0);
        assert_eq!(clean.bands[3], 0.0);
        assert_eq!(clean.bands[4], 3.5);
        assert_eq!(clean.bands[9], EQ_MAX_DB);

        assert!(!EQ_PRESETS.is_empty());
        for p in EQ_PRESETS {
            assert!((EQ_MIN_DB..=EQ_MAX_DB).contains(&p.preamp));
            assert!(p.bands.iter().all(|g| (EQ_MIN_DB..=EQ_MAX_DB).contains(g)));
            let s = EqSettings { enabled: true, preamp: p.preamp, bands: p.bands };
            assert_eq!(s.preset_name(), Some(p.name));
        }
        let custom = EqSettings { enabled: true, preamp: 1.5, bands: [1.0; EQ_BANDS] };
        assert_eq!(custom.preset_name(), None);
    }

    #[test]
    fn eq_settles_to_zero_in_silence() {
        for (rate, gain, step) in [(44100, 6.0, 0.05f32), (44100, -12.0, 0.31), (48000, 12.0, 0.007), (96000, 3.5, 0.11), (192000, 12.0, 0.0013)] {
            let mut eq = Equalizer::new(rate, EqSettings { enabled: true, preamp: 0.0, bands: [gain; EQ_BANDS] });
            for i in 0..rate / 4 {
                let s = (i as f32 * step).sin() * 0.5;
                eq.process_frame(&mut [s, -s * 0.7]);
            }
            for _ in 0..rate * 8 {
                eq.process_frame(&mut [0.0, 0.0]);
            }
            let quiet = eq.bands.iter().flat_map(|b| &b.state[..2]).all(|st| st.z1 == 0.0 && st.z2 == 0.0);
            assert!(quiet, "still ringing at {rate} Hz, {gain} dB");
        }
    }

    #[test]
    fn eq_live_updates_and_bypass_through_feeder() {
        let (mut f, mut prod, shared) = feeder(1000, 4096);
        let push = |prod: &mut Producer<f32>, frames: usize| {
            for _ in 0..frames {
                prod.push(0.4).unwrap();
                prod.push(-0.3).unwrap();
            }
        };
        push(&mut prod, 40);
        let mut out = vec![0f32; 80];
        f.fill(&mut out);
        for frame in out[40..].chunks_exact(2) {
            assert_eq!(frame[0].to_bits(), 0.4f32.to_bits());
            assert_eq!(frame[1].to_bits(), (-0.3f32).to_bits());
        }

        // Turn EQ on live: fades smoothly to -6 dB.
        shared.set_eq(EqSettings { enabled: true, preamp: -6.0, bands: [0.0; EQ_BANDS] });
        push(&mut prod, 40);
        f.fill(&mut out);
        let want = 0.4 * 10f32.powf(-6.0 / 20.0);
        assert!((out[78] - want).abs() < 1e-4, "got {}, want {want}", out[78]);
        assert!(out.chunks_exact(2).all(|c| c[0] >= want - 1e-4 && c[0] <= 0.4 + 1e-4));

        // Turn EQ back off live: returns to bit-exact passthrough after the ramp.
        shared.set_eq(EqSettings::default());
        push(&mut prod, 40);
        f.fill(&mut out);
        for frame in out[40..].chunks_exact(2) {
            assert_eq!(frame[0].to_bits(), 0.4f32.to_bits());
            assert_eq!(frame[1].to_bits(), (-0.3f32).to_bits());
        }
    }
}
