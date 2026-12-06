//! Opus packet header reading and decoding.
//!
//! The TOC byte carries the configuration, the channel count and the frame
//! count of one packet (RFC 6716 section 3.1). The decoder is a separately
//! maintained library used through its public API; no decoder code lives in
//! this repository.

use std::ops::Range;
use std::sync::Arc;

use symphonia_core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration as OpusDuration, Timestamp};
use symphonia_opus::OpusDecoder;

use crate::{Codec, Error, Stream};

/// The fields one packet's TOC byte states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Toc {
    pub config: u8,
    pub channels: u16,
    /// Frames the packet carries.
    pub frames: u32,
    /// Samples one frame holds at 48 kHz.
    pub frame_samples: u32,
}

impl Toc {
    /// Samples the packet decodes to at `rate`, which must divide 48 kHz.
    pub fn samples(&self, rate: u64) -> u64 {
        let rate = rate.clamp(1, 48_000);
        u64::from(self.frames) * u64::from(self.frame_samples) * rate / 48_000
    }
}

/// Reads a packet's TOC byte. `None` when the packet is too short for the
/// frame count it declares.
pub fn toc(packet: &[u8]) -> Option<Toc> {
    let first = *packet.first()?;
    let config = first >> 3;
    let stereo = (first >> 2) & 1 == 1;
    let frame_samples = match config {
        0..=11 => [480, 960, 1920, 2880][usize::from(config % 4)],
        12..=19 => [480, 960][usize::from(config % 2)],
        _ => [120, 240, 480, 960][usize::from(config % 4)],
    };
    let frames = match first & 0x03 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(*packet.get(1)? & 0x3F),
    };
    if frames == 0 {
        return None;
    }
    Some(Toc {
        config,
        channels: if stereo { 2 } else { 1 },
        frames,
        frame_samples,
    })
}

/// Decodes one stream's packets into interleaved 16-bit samples.
///
/// The payload is held through an [`Arc`], so a player can keep the decoder
/// across calls without borrowing the container.
pub struct Decoder {
    bytes: Arc<Vec<u8>>,
    packets: Vec<Range<usize>>,
    next: usize,
    channels: u16,
    inner: OpusDecoder,
    samples: Vec<i16>,
    /// Frames to drop after a seek.
    skip: u64,
}

impl Decoder {
    /// Builds a decoder for `stream` of the container in `bytes`.
    pub fn new(bytes: &Arc<Vec<u8>>, stream: &Stream) -> Result<Self, Error> {
        if stream.codec != Codec::Opus {
            return Err(Error::Unsupported(stream.codec));
        }
        let streams =
            lforge_rage9::adat::streams(bytes).map_err(|err| Error::Container(err.to_string()))?;
        let found = streams
            .iter()
            .find(|candidate| candidate.index == stream.index)
            .ok_or(Error::NoSuchStream(stream.index))?;
        let packets = lforge_rage9::adat::packets(found);
        if packets.is_empty() {
            return Err(Error::Packets(format!(
                "stream {} carries no packet",
                stream.index
            )));
        }
        // The packet slices borrow the payload; keep their positions instead so
        // the decoder can own the payload.
        let base = bytes.as_ptr() as usize;
        let ranges: Vec<Range<usize>> = packets
            .iter()
            .map(|packet| {
                let start = packet.as_ptr() as usize - base;
                start..start + packet.len()
            })
            .collect();
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1);
        head.push(stream.channels as u8);
        head.extend_from_slice(&0u16.to_le_bytes());
        head.extend_from_slice(&stream.sample_rate.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_OPUS)
            .with_sample_rate(stream.sample_rate)
            .with_extra_data(head.into_boxed_slice());
        let inner = OpusDecoder::try_new(&params, &AudioDecoderOptions::default())
            .map_err(|err| Error::Decode(err.to_string()))?;
        Ok(Self {
            bytes: Arc::clone(bytes),
            packets: ranges,
            next: 0,
            channels: stream.channels.max(1),
            inner,
            samples: Vec::new(),
            skip: 0,
        })
    }

    /// Restarts the stream at `frame`. Opus packets are independent, so a seek
    /// decodes from the first packet and drops the frames before the target.
    pub fn seek(&mut self, frame: u64) {
        self.next = 0;
        self.skip = frame;
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Decodes the next packet into `out`, which is cleared first. Returns the
    /// frames written; `0` means the stream ended.
    pub fn decode_next(&mut self, out: &mut Vec<i16>) -> Result<usize, Error> {
        out.clear();
        loop {
            let Some(range) = self.packets.get(self.next) else {
                return Ok(0);
            };
            let packet = &self.bytes[range.clone()];
            self.next += 1;
            let toc = toc(packet)
                .ok_or_else(|| Error::Packets("the packet has no readable frame header".into()))?;
            let packet = PacketRef::new(
                0,
                Timestamp::from(0u32),
                OpusDuration::from(toc.samples(48_000)),
                packet,
            );
            let buffer = self
                .inner
                .decode_ref(&packet)
                .map_err(|err| Error::Decode(err.to_string()))?;
            let channels = buffer.spec().channels().count();
            let frames = buffer.frames();
            if channels != usize::from(self.channels) {
                return Err(Error::Packets(format!(
                    "the packet decodes to {channels} channels, not {}",
                    self.channels
                )));
            }
            self.samples.resize(frames * channels, 0);
            buffer.copy_to_slice_interleaved(&mut self.samples[..]);
            let total = frames as u64;
            let drop = self.skip.min(total);
            self.skip -= drop;
            if drop == total {
                self.samples.clear();
                continue;
            }
            let start = drop as usize * channels;
            out.extend_from_slice(&self.samples[start..]);
            return Ok(frames - drop as usize);
        }
    }
}
