//! Pure-Rust PCM DSP processor for interleaved stereo 48 kHz `f32` audio frames.
//!
//! Supports volume scaling, a 15-band peaking equalizer (matching Lavalink band
//! center frequencies), and linear-interpolated timescale resampling.

use std::f32::consts::PI;

/// Output sample rate in Hz (Discord Voice / Opus standard).
pub const SAMPLE_RATE: u32 = 48_000;
/// Number of interleaved channels (stereo).
pub const CHANNELS: usize = 2;
/// Samples per channel in a single 20 ms frame at 48 kHz.
pub const FRAME_SAMPLES_PER_CHANNEL: usize = 960;
/// Total interleaved `f32` / `i16` samples in a single 20 ms stereo frame.
pub const FRAME_SAMPLES: usize = FRAME_SAMPLES_PER_CHANNEL * CHANNELS;
/// Total bytes for a single 20 ms stereo `s16le` frame.
pub const FRAME_BYTES: usize = FRAME_SAMPLES * std::mem::size_of::<i16>();
/// Number of equalizer bands (Lavalink standard).
pub const EQ_BANDS: usize = 15;

/// Standard Lavalink 15-band equalizer center frequencies (Hz).
pub const EQ_FREQUENCIES: [f32; EQ_BANDS] = [
    25.0, 40.0, 63.0, 100.0, 160.0, 250.0, 400.0, 630.0, 1_000.0, 1_600.0, 2_500.0, 4_000.0,
    6_300.0, 10_000.0, 16_000.0,
];

/// Quality factor (Q) for each peaking EQ band.
const EQ_Q: f32 = 1.414;
/// Minimum absolute EQ gain below which a band is bypassed.
const EQ_BYPASS_EPS: f32 = 1e-6;
/// Minimum/maximum allowed Lavalink EQ gain values.
const EQ_MIN_GAIN: f32 = -0.25;
const EQ_MAX_GAIN: f32 = 1.0;
/// Scale converting Lavalink gain units (`0.25` ≈ +6 dB) to decibels.
const EQ_GAIN_TO_DB: f32 = 24.0;
/// Maximum allowed linear volume multiplier.
const MAX_VOLUME: f32 = 50.0;
/// Safe bounds for combined resampling ratio.
const MIN_RESAMPLE_RATIO: f32 = 0.1;
const MAX_RESAMPLE_RATIO: f32 = 8.0;

/// Timescale parameters matching Lavalink's `timescale` filter.
///
/// Note: this pure-Rust implementation applies combined linear-interpolated
/// resampling (`speed * pitch * rate`). True pitch-preserving time-stretching
/// is not performed without a heavier SOLA/phase-vocoder stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimescaleParams {
    pub speed: f32,
    pub pitch: f32,
    pub rate: f32,
}

impl Default for TimescaleParams {
    fn default() -> Self {
        Self {
            speed: 1.0,
            pitch: 1.0,
            rate: 1.0,
        }
    }
}

impl TimescaleParams {
    /// Returns the combined playback/resampling ratio, clamped to safe bounds.
    pub fn effective_ratio(&self) -> f32 {
        let raw = self.speed * self.pitch * self.rate;
        if !raw.is_finite() || raw <= 0.0 {
            1.0
        } else {
            raw.clamp(MIN_RESAMPLE_RATIO, MAX_RESAMPLE_RATIO)
        }
    }

    pub fn is_identity(&self) -> bool {
        (self.effective_ratio() - 1.0).abs() < 1e-4
    }
}

/// Configuration for [`DspProcessor`].
#[derive(Debug, Clone, PartialEq)]
pub struct DspConfig {
    /// Linear volume multiplier (`1.0` = unity, clamped to `0.0..=5.0`).
    pub volume: f32,
    /// Per-band EQ gains in Lavalink range (`-0.25..=1.0`, `0.0` = flat).
    pub eq_gains: [f32; EQ_BANDS],
    /// Timescale resampling configuration.
    pub timescale: TimescaleParams,
}

impl Default for DspConfig {
    fn default() -> Self {
        Self {
            volume: 1.0,
            eq_gains: [0.0; EQ_BANDS],
            timescale: TimescaleParams::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    bypass: bool,
}

impl BiquadCoeffs {
    fn bypass() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            bypass: true,
        }
    }

    /// Computes peaking EQ biquad coefficients (RBJ Audio EQ Cookbook).
    fn peaking(sample_rate: f32, freq_hz: f32, q: f32, gain_db: f32) -> Self {
        if gain_db.abs() < 1e-4 || freq_hz <= 0.0 || freq_hz >= sample_rate * 0.5 {
            return Self::bypass();
        }
        let a = 10.0_f32.powf(gain_db / 40.0);
        let omega = 2.0 * PI * freq_hz / sample_rate;
        let sin_w = omega.sin();
        let cos_w = omega.cos();
        let alpha = sin_w / (2.0 * q);

        let b0 = 1.0 + alpha * a;
        let b1 = -2.0 * cos_w;
        let b2 = 1.0 - alpha * a;
        let a0 = 1.0 + alpha / a;
        let a1 = -2.0 * cos_w;
        let a2 = 1.0 - alpha / a;

        let inv_a0 = 1.0 / a0;
        Self {
            b0: b0 * inv_a0,
            b1: b1 * inv_a0,
            b2: b2 * inv_a0,
            a1: a1 * inv_a0,
            a2: a2 * inv_a0,
            bypass: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct BiquadState {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl BiquadState {
    #[inline]
    fn process(&mut self, c: &BiquadCoeffs, x: f32) -> f32 {
        let y = c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Stateful PCM DSP processor for interleaved stereo 48 kHz frames.
#[derive(Debug, Clone)]
pub struct DspProcessor {
    config: DspConfig,
    coeffs: [BiquadCoeffs; EQ_BANDS],
    state_l: [BiquadState; EQ_BANDS],
    state_r: [BiquadState; EQ_BANDS],
}

impl Default for DspProcessor {
    fn default() -> Self {
        Self::new(DspConfig::default())
    }
}

impl DspProcessor {
    /// Creates a new processor with the given configuration.
    pub fn new(mut config: DspConfig) -> Self {
        config.volume = sanitize_volume(config.volume);
        for g in &mut config.eq_gains {
            *g = sanitize_eq_gain(*g);
        }
        let mut proc = Self {
            config,
            coeffs: [BiquadCoeffs::bypass(); EQ_BANDS],
            state_l: [BiquadState::default(); EQ_BANDS],
            state_r: [BiquadState::default(); EQ_BANDS],
        };
        proc.recompute_all_eq();
        proc
    }

    pub fn with_defaults() -> Self {
        Self::default()
    }

    pub fn config(&self) -> &DspConfig {
        &self.config
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.config.volume = sanitize_volume(volume);
    }

    /// Sets the gain for a single EQ band (`0..EQ_BANDS`). Returns `false` if out of range.
    pub fn set_eq_band(&mut self, band: usize, gain: f32) -> bool {
        if band >= EQ_BANDS {
            return false;
        }
        let g = sanitize_eq_gain(gain);
        self.config.eq_gains[band] = g;
        self.coeffs[band] = coeff_for_band(band, g);
        true
    }

    /// Replaces EQ gains from a slice (bands beyond `gains.len()` are left unchanged).
    pub fn set_eq_gains(&mut self, gains: &[f32]) {
        for (band, &gain) in gains.iter().enumerate().take(EQ_BANDS) {
            self.set_eq_band(band, gain);
        }
    }

    pub fn set_timescale(&mut self, timescale: TimescaleParams) {
        self.config.timescale = timescale;
    }

    /// Clears biquad filter delay lines (useful on seek/track change).
    pub fn reset(&mut self) {
        self.state_l = [BiquadState::default(); EQ_BANDS];
        self.state_r = [BiquadState::default(); EQ_BANDS];
    }

    /// Processes an interleaved stereo 48 kHz `Vec<f32>` buffer through:
    /// volume scaling -> 15-band EQ -> timescale resampling -> hard clamp `[-1.0, 1.0]`.
    pub fn process(&mut self, samples: Vec<f32>) -> Vec<f32> {
        let mut output = self.mix_unclipped(samples);
        for sample in &mut output {
            *sample = sample.clamp(-1., 1.)
        }
        output
    }

    pub fn mix_unclipped(&mut self, mut samples: Vec<f32>) -> Vec<f32> {
        if samples.is_empty() {
            return samples;
        }

        // Ensure even length (complete stereo frame pairs).
        if samples.len() % CHANNELS != 0 {
            samples.pop();
        }

        let volume = self.config.volume;
        let apply_volume = (volume - 1.0).abs() > 1e-6;
        let has_eq = self.coeffs.iter().any(|c| !c.bypass);

        if apply_volume || has_eq {
            for frame in samples.chunks_exact_mut(CHANNELS) {
                let mut l = frame[0];
                let mut r = frame[1];

                if apply_volume {
                    l *= volume;
                    r *= volume;
                }

                if has_eq {
                    for band in 0..EQ_BANDS {
                        let c = &self.coeffs[band];
                        if !c.bypass {
                            l = self.state_l[band].process(c, l);
                            r = self.state_r[band].process(c, r);
                        }
                    }
                }

                frame[0] = l;
                frame[1] = r;
            }
        }

        let output = if self.config.timescale.is_identity() {
            samples
        } else {
            resample_stereo_linear(&samples, self.config.timescale.effective_ratio())
        };

        output
    }

    fn recompute_all_eq(&mut self) {
        for band in 0..EQ_BANDS {
            self.coeffs[band] = coeff_for_band(band, self.config.eq_gains[band]);
        }
    }
}

fn sanitize_volume(volume: f32) -> f32 {
    if !volume.is_finite() {
        1.0
    } else {
        volume.clamp(0.0, MAX_VOLUME)
    }
}

fn sanitize_eq_gain(gain: f32) -> f32 {
    if !gain.is_finite() {
        0.0
    } else {
        gain.clamp(EQ_MIN_GAIN, EQ_MAX_GAIN)
    }
}

fn coeff_for_band(band: usize, gain: f32) -> BiquadCoeffs {
    if gain.abs() < EQ_BYPASS_EPS {
        BiquadCoeffs::bypass()
    } else {
        BiquadCoeffs::peaking(
            SAMPLE_RATE as f32,
            EQ_FREQUENCIES[band],
            EQ_Q,
            gain * EQ_GAIN_TO_DB,
        )
    }
}

/// Linear-interpolated resampler operating on interleaved stereo pairs.
///
/// A `ratio > 1.0` speeds up / raises pitch (shorter output).
/// A `ratio < 1.0` slows down / lowers pitch (longer output).
fn resample_stereo_linear(input: &[f32], ratio: f32) -> Vec<f32> {
    let in_frames = input.len() / CHANNELS;
    if in_frames == 0 {
        return Vec::new();
    }
    if in_frames == 1 {
        return input.to_vec();
    }

    let out_frames = ((in_frames as f64) / (ratio as f64)).round().max(1.0) as usize;
    let mut output = Vec::with_capacity(out_frames * CHANNELS);

    let max_idx = (in_frames - 1) as f64;
    for i in 0..out_frames {
        let pos = (i as f64 * ratio as f64).min(max_idx);
        let idx0 = pos.floor() as usize;
        let idx1 = (idx0 + 1).min(in_frames - 1);
        let frac = (pos - idx0 as f64) as f32;

        let l0 = input[idx0 * CHANNELS];
        let r0 = input[idx0 * CHANNELS + 1];
        let l1 = input[idx1 * CHANNELS];
        let r1 = input[idx1 * CHANNELS + 1];

        output.push(l0 + (l1 - l0) * frac);
        output.push(r0 + (r1 - r0) * frac);
    }

    output
}

/// Converts signed 16-bit PCM samples to normalized `[-1.0, 1.0]` `f32`.
pub fn i16_to_f32(samples: &[i16]) -> Vec<f32> {
    const INV_SCALE: f32 = 1.0 / 32_768.0;
    samples.iter().map(|&s| s as f32 * INV_SCALE).collect()
}

/// Converts normalized `[-1.0, 1.0]` `f32` samples to signed 16-bit PCM.
pub fn f32_to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_stereo(freq_hz: f32, frames: usize, amp: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * CHANNELS);
        for n in 0..frames {
            let t = n as f32 / SAMPLE_RATE as f32;
            let s = (2.0 * PI * freq_hz * t).sin() * amp;
            out.push(s);
            out.push(s);
        }
        out
    }

    fn rms(samples: &[f32]) -> f32 {
        let sum_sq: f32 = samples.iter().map(|s| s * s).sum();
        (sum_sq / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn unity_passthrough_is_exact() {
        let mut dsp = DspProcessor::with_defaults();
        let input = sine_stereo(440.0, FRAME_SAMPLES_PER_CHANNEL, 0.5);
        let output = dsp.process(input.clone());
        assert_eq!(output.len(), input.len());
        for (a, b) in input.iter().zip(output.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn volume_scaling_and_clamping() {
        let mut dsp = DspProcessor::with_defaults();
        dsp.set_volume(0.0);
        let out_zero = dsp.process(vec![0.5, -0.5, 0.25, -0.25]);
        assert!(out_zero.iter().all(|&s| s == 0.0));

        dsp.set_volume(0.5);
        let out_half = dsp.process(vec![0.8, -0.6]);
        assert!((out_half[0] - 0.4).abs() < 1e-6);
        assert!((out_half[1] + 0.3).abs() < 1e-6);

        dsp.set_volume(4.0);
        let out_clamp = dsp.process(vec![0.5, -0.5]);
        assert_eq!(out_clamp, vec![1.0, -1.0]);
    }

    #[test]
    fn eq_boost_increases_target_band_energy() {
        let input = sine_stereo(1_000.0, FRAME_SAMPLES_PER_CHANNEL * 4, 0.25);
        let base_rms = rms(&input);

        let mut dsp = DspProcessor::with_defaults();
        // Band 8 is 1,000 Hz.
        assert!(dsp.set_eq_band(8, 0.5));
        let boosted = dsp.process(input.clone());
        assert!(rms(&boosted) > base_rms * 1.25);

        dsp.reset();
        assert!(dsp.set_eq_band(8, -0.25));
        let cut = dsp.process(input);
        assert!(rms(&cut) < base_rms * 0.85);
    }

    #[test]
    fn eq_out_of_range_band_returns_false() {
        let mut dsp = DspProcessor::with_defaults();
        assert!(!dsp.set_eq_band(EQ_BANDS, 0.5));
    }

    #[test]
    fn timescale_resamples_stereo_pairs() {
        let input = sine_stereo(440.0, FRAME_SAMPLES_PER_CHANNEL, 0.4);

        let mut fast = DspProcessor::with_defaults();
        fast.set_timescale(TimescaleParams {
            speed: 2.0,
            pitch: 1.0,
            rate: 1.0,
        });
        let fast_out = fast.process(input.clone());
        assert_eq!(fast_out.len(), FRAME_SAMPLES_PER_CHANNEL); // half as many stereo frames
        assert_eq!(fast_out.len() % 2, 0);
        for pair in fast_out.chunks_exact(2) {
            assert!((pair[0] - pair[1]).abs() < 1e-6);
        }

        let mut slow = DspProcessor::with_defaults();
        slow.set_timescale(TimescaleParams {
            speed: 0.5,
            pitch: 1.0,
            rate: 1.0,
        });
        let slow_out = slow.process(input);
        assert_eq!(slow_out.len(), FRAME_SAMPLES_PER_CHANNEL * 4); // double as many stereo frames
    }

    #[test]
    fn i16_f32_round_trip() {
        let samples = vec![-32768i16, -16384, 0, 16384, 32767];
        let floats = i16_to_f32(&samples);
        let back = f32_to_i16(&floats);
        for (a, b) in samples.iter().zip(back.iter()) {
            assert!((a - b).abs() <= 1);
        }
    }
}
