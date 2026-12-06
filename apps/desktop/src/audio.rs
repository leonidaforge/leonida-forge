//! Audio output for the media window.
//!
//! Decoding and transport live in `lforge-media` and in the media window; this
//! module only owns the output device: a bounded queue, the device callback, the
//! volume applied there, and the count of frames the device consumed. Closing
//! the window drops the [`Output`], which stops the device stream.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// The queue the decoder fills and the device drains, in interleaved frames.
pub const QUEUE_FRAMES: usize = 48_000;

/// State shared with the device callback.
pub struct Shared {
    queue: Mutex<VecDeque<f32>>,
    /// The callback consumes audio only while this is set.
    pub playing: AtomicBool,
    /// Volume as `f32` bits.
    pub volume: AtomicU32,
    pub muted: AtomicBool,
    /// Frames the device took from the queue since the last reset.
    pub frames_played: AtomicU64,
    /// Frames the callback asked for while the queue was empty.
    pub underruns: AtomicU64,
}

impl Shared {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::with_capacity(QUEUE_FRAMES * 2)),
            playing: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            frames_played: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
        }
    }

    /// Appends interleaved frames, up to the queue's capacity. Returns how many
    /// frames were queued.
    pub fn push(&self, samples: &[i16], channels: u16, device_channels: u16) -> usize {
        let mut queue = self.queue.lock().unwrap_or_else(|err| err.into_inner());
        let mut frames = 0;
        for frame in samples.chunks(usize::from(channels.max(1))) {
            if queue.len() / usize::from(device_channels.max(1)) >= QUEUE_FRAMES {
                break;
            }
            for slot in 0..usize::from(device_channels.max(1)) {
                let value = if slot < frame.len() {
                    frame[slot]
                } else if frame.len() == 1 {
                    frame[0]
                } else {
                    0
                };
                queue.push_back(f32::from(value) / 32_768.0);
            }
            frames += 1;
        }
        frames
    }

    pub fn clear(&self) {
        self.queue
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clear();
    }

    /// Frames waiting in the queue.
    pub fn queued(&self, device_channels: u16) -> usize {
        self.queue
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .len()
            / usize::from(device_channels.max(1))
    }

    pub fn reset_played(&self) {
        self.frames_played.store(0, Ordering::Relaxed);
    }

    pub fn played(&self) -> u64 {
        self.frames_played.load(Ordering::Relaxed)
    }
}

/// One open output device.
pub struct Output {
    _stream: cpal::Stream,
    shared: Arc<Shared>,
    device: String,
    channels: u16,
}

impl Output {
    /// Opens the default output device at 48 kHz. A device that does not accept
    /// 48 kHz is reported rather than resampled silently: every decoded stream
    /// is 48 kHz and a resampler would change what the user hears.
    pub fn open() -> Result<Self, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "no audio output device is available".to_string())?;
        let name = device
            .description()
            .map(|description| description.name().to_string())
            .unwrap_or_else(|_| "output device".to_string());
        let supported = device
            .supported_output_configs()
            .map_err(|err| format!("the output device reports no configuration: {err}"))?;
        let chosen = supported
            .filter(|range| range.min_sample_rate() <= 48_000 && range.max_sample_rate() >= 48_000)
            .max_by_key(|range| match range.sample_format() {
                cpal::SampleFormat::F32 => 2,
                cpal::SampleFormat::I16 => 1,
                _ => 0,
            })
            .and_then(|range| range.try_with_sample_rate(48_000))
            .ok_or_else(|| {
                format!(
                    "the output device {name} does not accept 48 kHz; every decoded stream runs at 48 kHz"
                )
            })?;
        let config: cpal::StreamConfig = chosen.config();
        let channels = config.channels;
        let shared = Arc::new(Shared::new());
        let callback_shared = Arc::clone(&shared);
        let on_error = |err| log::error!("audio output error: {err}");
        let stream = match chosen.sample_format() {
            cpal::SampleFormat::F32 => device
                .build_output_stream(
                    config,
                    move |data: &mut [f32], _| fill_f32(data, &callback_shared, channels),
                    on_error,
                    None,
                )
                .map_err(|err| format!("the output device cannot be opened: {err}"))?,
            cpal::SampleFormat::I16 => device
                .build_output_stream(
                    config,
                    move |data: &mut [i16], _| fill_i16(data, &callback_shared, channels),
                    on_error,
                    None,
                )
                .map_err(|err| format!("the output device cannot be opened: {err}"))?,
            other => {
                return Err(format!(
                    "the output device uses {other:?}, which this build does not write"
                ));
            }
        };
        stream
            .play()
            .map_err(|err| format!("the output stream cannot start: {err}"))?;
        Ok(Self {
            _stream: stream,
            shared,
            device: name,
            channels,
        })
    }

    pub fn shared(&self) -> Arc<Shared> {
        Arc::clone(&self.shared)
    }

    pub fn device(&self) -> &str {
        &self.device
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }
}

fn fill_f32(data: &mut [f32], shared: &Shared, channels: u16) {
    let volume = f32::from_bits(shared.volume.load(Ordering::Relaxed));
    let muted = shared.muted.load(Ordering::Relaxed);
    let playing = shared.playing.load(Ordering::Relaxed);
    let mut queue = shared.queue.lock().unwrap_or_else(|err| err.into_inner());
    let mut played = 0u64;
    let mut underruns = 0u64;
    for frame in data.chunks_mut(usize::from(channels.max(1))) {
        if !playing {
            frame.fill(0.0);
            continue;
        }
        let mut any = false;
        for slot in frame.iter_mut() {
            match queue.pop_front() {
                Some(value) => {
                    any = true;
                    *slot = if muted { 0.0 } else { value * volume };
                }
                None => *slot = 0.0,
            }
        }
        if any {
            played += 1;
        } else {
            underruns += 1;
        }
    }
    shared.frames_played.fetch_add(played, Ordering::Relaxed);
    if underruns > 0 {
        shared.underruns.fetch_add(underruns, Ordering::Relaxed);
    }
}

fn fill_i16(data: &mut [i16], shared: &Shared, channels: u16) {
    let volume = f32::from_bits(shared.volume.load(Ordering::Relaxed));
    let muted = shared.muted.load(Ordering::Relaxed);
    let playing = shared.playing.load(Ordering::Relaxed);
    let mut queue = shared.queue.lock().unwrap_or_else(|err| err.into_inner());
    let mut played = 0u64;
    let mut underruns = 0u64;
    for frame in data.chunks_mut(usize::from(channels.max(1))) {
        if !playing {
            frame.fill(0);
            continue;
        }
        let mut any = false;
        for slot in frame.iter_mut() {
            match queue.pop_front() {
                Some(value) => {
                    any = true;
                    let scaled = if muted { 0.0 } else { value * volume };
                    *slot = (scaled.clamp(-1.0, 1.0) * 32_767.0) as i16;
                }
                None => *slot = 0,
            }
        }
        if any {
            played += 1;
        } else {
            underruns += 1;
        }
    }
    shared.frames_played.fetch_add(played, Ordering::Relaxed);
    if underruns > 0 {
        shared.underruns.fetch_add(underruns, Ordering::Relaxed);
    }
}
