//! Audio output for the media window.
//!
//! The layers are kept apart so the same logic can serve a different window
//! later: [`negotiate`] chooses a device configuration from what the device
//! reports, [`engine`] decodes and converts and pumps a queue, [`device`] owns
//! the platform stream and its real-time callback, and [`mapping`] places
//! stream channels on the device layout. Only [`device`] knows about the audio
//! backend.

pub mod device;
pub mod engine;
pub mod mapping;
pub mod negotiate;

use cpal::traits::{DeviceTrait, HostTrait};

pub use device::{Output, Sink};
pub use engine::{Backend, Command, Engine, Status, Transport};

/// The platform backend: the default output device of the default host.
pub struct HostBackend;

impl Backend for HostBackend {
    fn open(&mut self, stream_rate: u32) -> Result<Box<dyn Sink>, String> {
        Ok(Box::new(Output::open(stream_rate)?))
    }

    fn default_device(&mut self) -> Option<String> {
        cpal::default_host()
            .default_output_device()
            .and_then(|device| device.id().ok())
            .map(|id| id.to_string())
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Synthetic containers for tests. No game data is involved.

    use lforge_rage9::adat;

    /// A 20 ms CELT fullband packet of silence, stereo.
    pub const SILENT_STEREO: [u8; 3] = [0xFC, 0xFF, 0xFE];

    /// The same packet in mono.
    pub const SILENT_MONO: [u8; 3] = [0xF8, 0xFF, 0xFE];

    /// A stereo bank of `packets` 20 ms frames in one stream.
    pub fn silent_bank(packets: usize) -> Vec<u8> {
        streams(&[(&SILENT_STEREO, packets)])
    }

    /// A mono bank of `packets` 20 ms frames in one stream.
    pub fn mono_bank(packets: usize) -> Vec<u8> {
        streams(&[(&SILENT_MONO, packets)])
    }

    /// A stereo bank holding two streams of `packets` frames each.
    pub fn pair_bank(packets: usize) -> Vec<u8> {
        streams(&[(&SILENT_STEREO, packets), (&SILENT_STEREO, packets)])
    }

    /// Builds an ADAT container of variant `0xFF21` with one stream per entry.
    fn streams(plan: &[(&[u8], usize)]) -> Vec<u8> {
        let count = plan.len();
        let record_start = 0x14 + 10 * count;
        let data_offset = record_start + 2 * count * adat::RECORD_LEN as usize;
        // The phrase bodies sit first in the data area, in stream order; the
        // stream bodies follow in the same order.
        let phrase_at: Vec<usize> = (0..count).map(|index| data_offset + index * 32).collect();
        let mut stream_at = Vec::with_capacity(count);
        let mut bodies = Vec::with_capacity(count);
        let mut cursor = data_offset + count * 32;
        for (packet, packets) in plan {
            let mut body = Vec::new();
            for _ in 0..*packets {
                body.extend_from_slice(&(packet.len() as u16).to_le_bytes());
                body.extend_from_slice(packet);
            }
            body.resize(adat::BLOCK_LEN, 0);
            stream_at.push(cursor);
            cursor += body.len();
            bodies.push(body);
        }
        let mut bytes = vec![0u8; record_start];
        bytes[..4].copy_from_slice(b"ADAT");
        bytes[4..6].copy_from_slice(&1u16.to_le_bytes());
        bytes[6..8].copy_from_slice(&0xFF21u16.to_le_bytes());
        bytes[8..12].copy_from_slice(&(count as u32).to_le_bytes());
        bytes[12..16].copy_from_slice(&(data_offset as u32).to_le_bytes());
        let mut records = Vec::new();
        for index in 0..count {
            let phrase =
                (u64::from(adat::TYPE_PHRASE) << 56) | ((32u64) << 28) | phrase_at[index] as u64;
            let stream = (u64::from(adat::TYPE_STREAM) << 56)
                | ((bodies[index].len() as u64) << 28)
                | stream_at[index] as u64;
            records.push(phrase.to_le_bytes());
            records.push(stream.to_le_bytes());
        }
        for record in records {
            bytes.extend_from_slice(&record);
        }
        for (_, packets) in plan {
            let mut phrase = vec![0u8; 32];
            phrase[..4].copy_from_slice(&(*packets as u32 * 1920).to_le_bytes());
            phrase[8..10].copy_from_slice(&48_000u16.to_le_bytes());
            phrase[0x1C] = adat::CODEC_FRAMED;
            bytes.extend_from_slice(&phrase);
        }
        for body in bodies {
            bytes.extend_from_slice(&body);
        }
        bytes
    }
}
