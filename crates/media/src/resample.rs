//! Sample-rate conversion for playback.
//!
//! A device may not accept the stream's sample rate. Rather than dropping or
//! repeating samples, this converts with a windowed-sinc kernel: a polyphase
//! table of weights is built once, each output frame sums `2 * half` input
//! frames around it, and the input history is kept as the caller feeds chunks,
//! so a chunk boundary does not change the result.
//!
//! The kernel cutoff follows the conversion direction. Upsampling keeps the
//! source band and interpolates it; downsampling first narrows the band to the
//! target Nyquist frequency so content that cannot be represented is removed
//! instead of folding back. The weights of every phase are normalised to unity
//! gain, so a constant input stays constant and no frame gains level.
//!
//! Interleaved frames are converted channel by channel with one shared
//! position, which keeps the channels aligned.

/// Fractional phases in the weight table. A position is rounded to the nearest
/// phase; at 1/512 of a sample the weight error is far below 16-bit resolution.
const PHASES: usize = 512;

/// Taps per side before widening for downsampling.
const BASE_HALF: usize = 16;

/// Taps per side for the first downsampling ratio. Downsampling needs a narrow
/// transition band between the cutoff and the target Nyquist frequency, which
/// costs taps; the width then scales with the ratio.
const DOWNSAMPLE_HALF: usize = 40;

/// The cutoff sits this far below the target Nyquist frequency, which leaves
/// room for the transition band the window can reach.
const CUTOFF_MARGIN: f64 = 0.95;

/// Widest kernel, in input frames per side.
const MAX_HALF: usize = 64;

/// Converts interleaved frames from one rate to another.
#[derive(Debug, Clone)]
pub struct Resampler {
    source_rate: u32,
    target_rate: u32,
    channels: usize,
    /// Input frames consumed per output frame.
    step: f64,
    half: usize,
    /// `PHASES * 2 * half` weights, one row per phase.
    table: Vec<f32>,
    /// Interleaved input frames from absolute index `base` onwards. The start
    /// carries `half - 1` frames of silence so the kernel can read before the
    /// first real frame.
    history: Vec<f32>,
    /// Absolute source-frame index of `history[0]`; negative at the start.
    base: i64,
    /// Absolute source-frame position of the next output frame.
    position: f64,
    /// Source frames received, used to bound the flush tail.
    fed: i64,
    /// During a flush, the position at which emitting stops.
    limit: Option<f64>,
    /// Set once the conversation has been flushed.
    drained: bool,
}

impl Resampler {
    pub fn new(source_rate: u32, target_rate: u32, channels: u16) -> Self {
        let source_rate = source_rate.max(1);
        let target_rate = target_rate.max(1);
        let channels = usize::from(channels.max(1));
        let step = f64::from(source_rate) / f64::from(target_rate);
        let widened = (DOWNSAMPLE_HALF as f64 * step.max(1.0)).ceil() as usize;
        let half = widened.clamp(BASE_HALF, MAX_HALF);
        let table = if source_rate == target_rate {
            Vec::new()
        } else {
            weights(step, half)
        };
        let mut resampler = Self {
            source_rate,
            target_rate,
            channels,
            step,
            half,
            table,
            history: Vec::new(),
            base: 0,
            position: 0.0,
            fed: 0,
            limit: None,
            drained: false,
        };
        resampler.reset();
        resampler
    }

    pub fn source_rate(&self) -> u32 {
        self.source_rate
    }

    pub fn target_rate(&self) -> u32 {
        self.target_rate
    }

    /// True when the rates match and samples pass through unchanged.
    pub fn is_identity(&self) -> bool {
        self.source_rate == self.target_rate
    }

    /// The smallest input lead, in frames, the kernel needs before it can emit
    /// the frame at the current position.
    pub fn lookahead(&self) -> usize {
        if self.is_identity() { 0 } else { self.half }
    }

    /// Restarts at the beginning. The output after a reset is the output of a
    /// fresh converter fed the same input.
    pub fn reset(&mut self) {
        let lead = (self.half - 1) * self.channels;
        self.history.clear();
        self.history.resize(lead, 0.0);
        self.base = -((self.half - 1) as i64);
        self.position = 0.0;
        self.fed = 0;
        self.limit = None;
        self.drained = false;
    }

    /// Appends the converted form of `input` to `out`. `input` holds whole
    /// interleaved frames. A trailing partial frame is ignored.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        self.drained = false;
        if self.is_identity() {
            let whole = input.len() - input.len() % self.channels;
            out.extend_from_slice(&input[..whole]);
            let frames = whole / self.channels;
            self.base += frames as i64;
            self.position += frames as f64;
            self.fed += frames as i64;
            return;
        }
        self.history.extend_from_slice(input);
        self.fed += (input.len() / self.channels) as i64;
        self.convert(out);
    }

    /// Emits the tail that the kernel still holds, as if the stream were
    /// followed by silence. Calling it twice emits nothing more. The tail stops
    /// once the real input is covered, so its length does not follow the
    /// padding.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if self.is_identity() || self.drained {
            return;
        }
        self.limit = Some(self.fed as f64);
        let padding = (self.half + 2) * self.channels;
        self.history.extend(std::iter::repeat_n(0.0, padding));
        self.convert(out);
        self.limit = None;
        self.drained = true;
    }

    fn convert(&mut self, out: &mut Vec<f32>) {
        let channels = self.channels;
        let taps = 2 * self.half;
        let first = self.half - 1;
        loop {
            let available = self.base as f64 + (self.history.len() / channels) as f64;
            // The kernel reads frames [k - first, k + half], so the last frame
            // it needs must already be in the history.
            if self.position + self.half as f64 >= available {
                break;
            }
            if self.limit.is_some_and(|limit| self.position > limit) {
                break;
            }
            let k = self.position.floor();
            let frac = self.position - k;
            let phase = ((frac * PHASES as f64) as usize).min(PHASES - 1);
            let row = &self.table[phase * taps..(phase + 1) * taps];
            let start = k as i64 - first as i64 - self.base;
            for channel in 0..channels {
                let mut sum = 0.0f32;
                for (tap, weight) in row.iter().enumerate() {
                    let index = start + tap as i64;
                    debug_assert!(index >= 0 && (index as usize) < self.history.len() / channels);
                    sum += weight * self.history[index as usize * channels + channel];
                }
                out.push(sum);
            }
            self.position += self.step;
        }
        // Keep only the frames the next output still reads.
        let keep = (self.position.floor() as i64 - first as i64).max(self.base);
        let drop = (((keep - self.base) as usize) * channels).min(self.history.len());
        if drop > 0 {
            self.history.drain(..drop);
            self.base += (drop / channels) as i64;
        }
    }
}

/// Builds one row of weights per fractional phase.
fn weights(step: f64, half: usize) -> Vec<f32> {
    let taps = 2 * half;
    let mut table = vec![0.0f32; PHASES * taps];
    // Downsampling must band-limit to below the target Nyquist frequency, with
    // a margin for the transition band the window can reach.
    let cutoff = (1.0 / step).min(1.0) * if step > 1.0 { CUTOFF_MARGIN } else { 1.0 };
    for phase in 0..PHASES {
        let frac = phase as f64 / PHASES as f64;
        let row = &mut table[phase * taps..(phase + 1) * taps];
        let mut sum = 0.0f64;
        for (tap, weight) in row.iter_mut().enumerate() {
            let offset = tap as f64 - (half - 1) as f64 - frac;
            let window = blackman(offset / half as f64);
            let value = cutoff * sinc(cutoff * offset) * window;
            *weight = value as f32;
            sum += value;
        }
        // Unity gain at every phase: a constant input stays constant.
        if sum.abs() > f64::EPSILON {
            for weight in row.iter_mut() {
                *weight /= sum as f32;
            }
        }
    }
    table
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let scaled = std::f64::consts::PI * x;
        scaled.sin() / scaled
    }
}

/// Blackman window over -1..=1, zero outside.
fn blackman(x: f64) -> f64 {
    if x.abs() > 1.0 {
        return 0.0;
    }
    let t = std::f64::consts::PI * (x + 1.0);
    0.42 - 0.5 * t.cos() + 0.08 * (2.0 * t).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Interleaved sine frames at `rate` for `frames` frames.
    fn sine(rate: u32, hz: f64, frames: usize, channels: usize, amplitude: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * channels);
        for frame in 0..frames {
            let t = frame as f64 / f64::from(rate);
            let value = amplitude * (2.0 * std::f64::consts::PI * hz * t).sin() as f32;
            for _ in 0..channels {
                out.push(value);
            }
        }
        out
    }

    /// Straight-through comparison against an ideal sine at the target rate,
    /// skipping the kernel's ramp-in and flush tail.
    fn worst_error(output: &[f32], rate: u32, hz: f64, channels: usize, amplitude: f64) -> f32 {
        let frames = output.len() / channels;
        let skip = 64;
        let mut worst: f32 = 0.0;
        for frame in skip..frames - skip {
            let t = frame as f64 / f64::from(rate);
            let ideal = (amplitude * (2.0 * std::f64::consts::PI * hz * t).sin()) as f32;
            let got = output[frame * channels];
            worst = worst.max((got - ideal).abs());
        }
        worst
    }

    #[test]
    fn matching_rates_pass_samples_through_unchanged() {
        let mut resampler = Resampler::new(48_000, 48_000, 2);
        assert!(resampler.is_identity());
        assert_eq!(resampler.lookahead(), 0);
        let input = sine(48_000, 440.0, 1_000, 2, 1.0);
        let mut out = Vec::new();
        resampler.process(&input, &mut out);
        assert_eq!(out, input);
        let mut tail = Vec::new();
        resampler.flush(&mut tail);
        assert!(tail.is_empty());
    }

    #[test]
    fn a_constant_input_stays_constant_at_every_ratio() {
        for (source, target) in [
            (48_000u32, 44_100u32),
            (44_100, 48_000),
            (48_000, 96_000),
            (48_000, 192_000),
            (96_000, 48_000),
        ] {
            let mut resampler = Resampler::new(source, target, 1);
            let input = vec![0.5f32; 4_000];
            let mut out = Vec::new();
            resampler.process(&input, &mut out);
            resampler.flush(&mut out);
            assert!(!out.is_empty(), "{source} to {target} produced nothing");
            // The ramp in and out of the kernel is excluded; the steady part
            // must keep the level exactly.
            for value in &out[512..out.len() - 512] {
                assert!(
                    (value - 0.5).abs() < 1e-4,
                    "{source} to {target} scaled a constant to {value}"
                );
            }
        }
    }

    #[test]
    fn the_converted_rate_is_the_requested_one() {
        for (source, target) in [(48_000u32, 44_100u32), (48_000, 96_000), (48_000, 44_100)] {
            let mut resampler = Resampler::new(source, target, 2);
            let frames = 48_000;
            let input = sine(source, 440.0, frames, 2, 0.5);
            let mut out = Vec::new();
            resampler.process(&input, &mut out);
            resampler.flush(&mut out);
            let produced = out.len() / 2;
            let expected = (frames as u64 * u64::from(target) / u64::from(source)) as usize;
            let drift = produced.abs_diff(expected);
            assert!(
                drift <= 2,
                "{source} to {target} produced {produced} frames, expected {expected}"
            );
        }
    }

    #[test]
    fn a_tone_survives_44k_to_48k() {
        let mut resampler = Resampler::new(44_100, 48_000, 1);
        let input = sine(44_100, 1_000.0, 44_100, 1, 0.9);
        let mut out = Vec::new();
        resampler.process(&input, &mut out);
        resampler.flush(&mut out);
        let worst = worst_error(&out, 48_000, 1_000.0, 1, 0.9);
        assert!(worst < 0.002, "44.1k to 48k error {worst}");
    }

    #[test]
    fn a_tone_survives_48k_to_96k() {
        let mut resampler = Resampler::new(48_000, 96_000, 1);
        let input = sine(48_000, 1_000.0, 48_000, 1, 0.9);
        let mut out = Vec::new();
        resampler.process(&input, &mut out);
        resampler.flush(&mut out);
        let worst = worst_error(&out, 96_000, 1_000.0, 1, 0.9);
        assert!(worst < 0.002, "48k to 96k error {worst}");
    }

    #[test]
    fn a_tone_survives_48k_to_44k() {
        let mut resampler = Resampler::new(48_000, 44_100, 1);
        let input = sine(48_000, 1_000.0, 48_000, 1, 0.9);
        let mut out = Vec::new();
        resampler.process(&input, &mut out);
        resampler.flush(&mut out);
        let worst = worst_error(&out, 44_100, 1_000.0, 1, 0.9);
        assert!(worst < 0.002, "48k to 44.1k error {worst}");
    }

    /// A tone above the target Nyquist frequency must not appear in the
    /// output: without band-limiting it would fold back as an audible whistle.
    #[test]
    fn downsampling_removes_content_above_the_target_nyquist() {
        let mut resampler = Resampler::new(48_000, 44_100, 1);
        // 23 kHz is above 22.05 kHz and below the source Nyquist frequency.
        let input = sine(48_000, 23_000.0, 48_000, 1, 0.9);
        let mut out = Vec::new();
        resampler.process(&input, &mut out);
        resampler.flush(&mut out);
        let steady = &out[128..out.len() - 128];
        let peak = steady
            .iter()
            .fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!(peak < 0.05, "aliased energy peak {peak}");
    }

    /// Chunk boundaries must not change the signal: the same input fed in
    /// pieces has to give the same samples as one call.
    #[test]
    fn chunking_does_not_change_the_output() {
        let input = sine(48_000, 997.0, 5_000, 2, 0.7);
        let mut whole = Vec::new();
        let mut resampler = Resampler::new(48_000, 44_100, 2);
        resampler.process(&input, &mut whole);

        let mut pieces = Vec::new();
        let mut resampler = Resampler::new(48_000, 44_100, 2);
        for chunk in input.chunks(2 * 333) {
            resampler.process(chunk, &mut pieces);
        }
        assert_eq!(whole, pieces);
    }

    #[test]
    fn a_reset_matches_a_fresh_converter() {
        let input = sine(48_000, 440.0, 2_000, 1, 0.5);
        let mut fresh = Vec::new();
        Resampler::new(48_000, 44_100, 1).process(&input, &mut fresh);

        let mut resampler = Resampler::new(48_000, 44_100, 1);
        let mut discarded = Vec::new();
        resampler.process(&sine(48_000, 200.0, 1_000, 1, 0.5), &mut discarded);
        resampler.reset();
        let mut after = Vec::new();
        resampler.process(&input, &mut after);
        assert_eq!(fresh, after);
    }

    #[test]
    fn flushing_twice_emits_nothing_more() {
        let mut resampler = Resampler::new(48_000, 44_100, 1);
        let mut out = Vec::new();
        resampler.process(&sine(48_000, 440.0, 500, 1, 0.5), &mut out);
        let mut first = Vec::new();
        resampler.flush(&mut first);
        assert!(!first.is_empty());
        let mut second = Vec::new();
        resampler.flush(&mut second);
        assert!(second.is_empty());
    }

    #[test]
    fn the_kernel_keeps_unit_gain_for_every_phase() {
        let table = weights(48_000.0 / 44_100.0, 18);
        for phase in 0..PHASES {
            let row = &table[phase * 36..(phase + 1) * 36];
            let sum: f32 = row.iter().sum();
            assert!((sum - 1.0).abs() < 1e-6, "phase {phase} sums to {sum}");
        }
    }
}
