//! Writing a decoded stream as a RIFF/WAVE file.
//!
//! The writer decodes from the first packet every time, independent of the
//! device and of what the player is doing. Samples are written as signed
//! 16-bit little-endian PCM, which is the representation the decoder produces
//! and the one the reference comparisons used, so no additional lossy step is
//! introduced. The header sizes are patched once the last frame has been
//! written; a stream whose size a 32-bit RIFF chunk cannot hold is refused
//! before anything is published.

use std::io::{Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{Decoder, Error, Stream};

/// Bytes of the fixed part of a WAV file: 12-byte RIFF header, 24-byte fmt
/// chunk and the 8-byte data chunk header.
pub const HEADER_BYTES: u64 = 44;

/// The largest data chunk a standard WAV file can describe.
pub const MAX_DATA_BYTES: u64 = u32::MAX as u64 - (HEADER_BYTES - 8);

/// What one export wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    pub frames: u64,
    pub channels: u16,
    pub sample_rate: u32,
    /// Total bytes of the file, header included.
    pub bytes: u64,
}

/// Decodes the whole of `stream` and writes it to `dest` as WAV.
///
/// `progress` receives the bytes of sample data written so far and must not
/// block. Cancelling stops at the next packet.
pub fn write_stream<W: Write + Seek>(
    dest: &mut W,
    bytes: &Arc<Vec<u8>>,
    stream: &Stream,
    progress: &dyn Fn(u64),
    cancel: &AtomicBool,
) -> Result<Written, Error> {
    if !stream.playable() {
        return Err(Error::Unsupported(stream.codec));
    }
    let channels = stream.channels.max(1);
    let sample_rate = stream.sample_rate.max(1);
    let block_align = u64::from(channels) * 2;
    let data_bytes = stream.frames.saturating_mul(block_align);
    if data_bytes > MAX_DATA_BYTES {
        return Err(Error::Wav(format!(
            "the stream is {data_bytes} bytes of samples, which a standard WAV file cannot describe"
        )));
    }
    write_header(dest, channels, sample_rate, block_align, data_bytes as u32)?;

    let mut decoder = Decoder::new(bytes, stream)?;
    let mut samples = Vec::new();
    let mut frames = 0u64;
    let mut written = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let produced = decoder.decode_next(&mut samples)?;
        if produced == 0 {
            break;
        }
        let mut chunk = Vec::with_capacity(samples.len() * 2);
        for sample in &samples {
            chunk.extend_from_slice(&sample.to_le_bytes());
        }
        dest.write_all(&chunk)
            .map_err(|err| Error::Wav(format!("the file cannot be written: {err}")))?;
        frames += produced as u64;
        written += chunk.len() as u64;
        progress(written);
    }
    if written > data_bytes {
        return Err(Error::Wav(format!(
            "the stream decoded to {written} bytes of samples, more than the {data_bytes} the descriptor implies"
        )));
    }
    // Patch the sizes now that the real length is known.
    let total = HEADER_BYTES + written;
    dest.seek(SeekFrom::Start(4))
        .and_then(|_| dest.write_all(&((total - 8) as u32).to_le_bytes()))
        .and_then(|_| dest.seek(SeekFrom::Start(40)))
        .and_then(|_| dest.write_all(&(written as u32).to_le_bytes()))
        .map_err(|err| Error::Wav(format!("the header cannot be completed: {err}")))?;
    dest.flush()
        .map_err(|err| Error::Wav(format!("the file cannot be written: {err}")))?;
    Ok(Written {
        frames,
        channels,
        sample_rate,
        bytes: total,
    })
}

fn write_header<W: Write>(
    dest: &mut W,
    channels: u16,
    sample_rate: u32,
    block_align: u64,
    data_bytes: u32,
) -> Result<(), Error> {
    let mapped = |err: std::io::Error| Error::Wav(format!("the file cannot be written: {err}"));
    let byte_rate = block_align * u64::from(sample_rate);
    let mut header = Vec::with_capacity(HEADER_BYTES as usize);
    header.extend_from_slice(b"RIFF");
    // The size is patched after the samples are written; a zero here is a
    // placeholder that never reaches a published file.
    header.extend_from_slice(&0u32.to_le_bytes());
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&channels.to_le_bytes());
    header.extend_from_slice(&sample_rate.to_le_bytes());
    header.extend_from_slice(&(byte_rate as u32).to_le_bytes());
    header.extend_from_slice(&(block_align as u16).to_le_bytes());
    header.extend_from_slice(&16u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_bytes.to_le_bytes());
    dest.write_all(&header).map_err(mapped)
}

/// The fields a reader sees in a WAV header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub riff_size: u32,
    pub channels: u16,
    pub sample_rate: u32,
    pub byte_rate: u32,
    pub block_align: u16,
    pub bits: u16,
    pub data_bytes: u32,
}

/// Reads the header of a WAV file this module wrote. Used by tests and by the
/// verification runs outside the product.
pub fn read_header(bytes: &[u8]) -> Option<Header> {
    if bytes.len() < HEADER_BYTES as usize || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let u32_at =
        |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    if &bytes[12..16] != b"fmt " || &bytes[36..40] != b"data" {
        return None;
    }
    Some(Header {
        riff_size: u32_at(4),
        channels: u16_at(22),
        sample_rate: u32_at(24),
        byte_rate: u32_at(28),
        block_align: u16_at(32),
        bits: u16_at(34),
        data_bytes: u32_at(40),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bank;

    /// A one-stream container of `packets` silence frames, at 48 kHz.
    fn bank(silence: &[u8], packets: usize) -> Arc<Vec<u8>> {
        Arc::new(crate::fixtures::silence_bank(silence, packets))
    }

    fn export(bytes: &Arc<Vec<u8>>, stream: &Stream) -> Vec<u8> {
        let mut file = std::io::Cursor::new(Vec::new());
        write_stream(&mut file, bytes, stream, &|_| {}, &AtomicBool::new(false)).unwrap();
        file.into_inner()
    }

    #[test]
    fn a_stereo_stream_writes_a_pcm_header_of_the_right_size() {
        let bytes = bank(&crate::fixtures::SILENT_STEREO, 2);
        let bank = Bank::open(&bytes).unwrap();
        let stream = bank.streams()[0].clone();
        let file = export(&bytes, &stream);
        let header = read_header(&file).unwrap();
        assert_eq!(header.channels, 2);
        assert_eq!(header.sample_rate, 48_000);
        assert_eq!(header.bits, 16);
        assert_eq!(header.block_align, 4);
        assert_eq!(header.byte_rate, 192_000);
        assert_eq!(header.data_bytes, 1_920 * 4);
        assert_eq!(header.riff_size as u64, file.len() as u64 - 8);
        assert_eq!(file.len() as u64, HEADER_BYTES + 1_920 * 4);
    }

    #[test]
    fn a_mono_stream_writes_one_channel_per_frame() {
        let bytes = bank(&crate::fixtures::SILENT_MONO, 2);
        let bank = Bank::open(&bytes).unwrap();
        let stream = bank.streams()[0].clone();
        let file = export(&bytes, &stream);
        let header = read_header(&file).unwrap();
        assert_eq!(header.channels, 1);
        assert_eq!(header.block_align, 2);
        assert_eq!(header.data_bytes, 1_920 * 2);
    }

    #[test]
    fn the_samples_are_the_decoder_output_in_little_endian() {
        let bytes = bank(&crate::fixtures::SILENT_STEREO, 2);
        let bank = Bank::open(&bytes).unwrap();
        let stream = bank.streams()[0].clone();
        let file = export(&bytes, &stream);

        let mut decoder = Decoder::new(&bytes, &stream).unwrap();
        let mut expected = Vec::new();
        let mut packet = Vec::new();
        loop {
            let produced = decoder.decode_next(&mut packet).unwrap();
            if produced == 0 {
                break;
            }
            expected.extend_from_slice(&packet);
        }
        assert_eq!(expected.len(), 1_920 * 2);
        let mut pcm = Vec::with_capacity(expected.len() * 2);
        for sample in &expected {
            pcm.extend_from_slice(&sample.to_le_bytes());
        }
        assert_eq!(&file[HEADER_BYTES as usize..], pcm.as_slice());
    }

    #[test]
    fn the_result_reports_what_it_wrote() {
        let bytes = bank(&crate::fixtures::SILENT_STEREO, 2);
        let bank = Bank::open(&bytes).unwrap();
        let stream = bank.streams()[0].clone();
        let mut file = std::io::Cursor::new(Vec::new());
        let written =
            write_stream(&mut file, &bytes, &stream, &|_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(written.frames, 1_920);
        assert_eq!(written.channels, 2);
        assert_eq!(written.sample_rate, 48_000);
        assert_eq!(written.bytes, HEADER_BYTES + 1_920 * 4);
    }

    #[test]
    fn progress_runs_up_to_the_data_size() {
        let bytes = bank(&crate::fixtures::SILENT_STEREO, 3);
        let bank = Bank::open(&bytes).unwrap();
        let stream = bank.streams()[0].clone();
        let seen = std::sync::Mutex::new(Vec::new());
        let mut file = std::io::Cursor::new(Vec::new());
        let report = |value: u64| seen.lock().unwrap().push(value);
        write_stream(&mut file, &bytes, &stream, &report, &AtomicBool::new(false)).unwrap();
        let values = seen.lock().unwrap().clone();
        assert_eq!(values.first().copied(), Some(960 * 4));
        assert_eq!(values.last().copied(), Some((2_880 * 4) as u64));
        assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn cancelling_stops_and_reports_it() {
        let bytes = bank(&crate::fixtures::SILENT_STEREO, 4);
        let bank = Bank::open(&bytes).unwrap();
        let stream = bank.streams()[0].clone();
        let cancel = AtomicBool::new(true);
        let mut file = std::io::Cursor::new(Vec::new());
        let result = write_stream(&mut file, &bytes, &stream, &|_| {}, &cancel);
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    }

    #[test]
    fn a_stream_too_large_for_a_riff_chunk_is_refused() {
        let bytes = bank(&crate::fixtures::SILENT_STEREO, 1);
        let bank = Bank::open(&bytes).unwrap();
        let mut stream = bank.streams()[0].clone();
        // A frame count that cannot fit a 32-bit data chunk.
        stream.frames = MAX_DATA_BYTES / 4 + 1;
        let mut file = std::io::Cursor::new(Vec::new());
        let result = write_stream(&mut file, &bytes, &stream, &|_| {}, &AtomicBool::new(false));
        assert!(matches!(result, Err(Error::Wav(_))), "{result:?}");
        assert!(file.into_inner().is_empty(), "nothing is written first");
    }

    #[test]
    fn an_unplayable_stream_is_refused() {
        let bytes = bank(&crate::fixtures::SILENT_STEREO, 1);
        let bank = Bank::open(&bytes).unwrap();
        let mut stream = bank.streams()[0].clone();
        stream.codec = crate::Codec::Unsupported(0x02);
        let mut file = std::io::Cursor::new(Vec::new());
        let result = write_stream(&mut file, &bytes, &stream, &|_| {}, &AtomicBool::new(false));
        assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
    }

    #[test]
    fn a_header_this_module_did_not_write_is_not_read() {
        assert!(read_header(b"not a wave file at all, no").is_none());
        assert!(read_header(&[0u8; 44]).is_none());
    }
}
