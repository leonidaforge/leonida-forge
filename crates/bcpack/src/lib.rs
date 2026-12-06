//! BCPack (Xbox Series MDU) decoding to BCn block bytes.
//!
//! The block bytes are stored in the chunk's stream order, which is the
//! Gfx10 tile order of a texture; detiling stays the caller's step. Only BC1
//! and BC7 reconstruction is implemented here. A chunk whose reconstruction
//! needs a table entry the bundled tables do not establish is refused, never
//! zero-filled.
//!
//! The constants live in [`tables`] and record their source hashes. The
//! entropy model is Microsoft's MIT-licensed `silicon-rans` MDU tables; the
//! BC1/BC7 presets are the reference decoder tables bundled by `bcpack-rs`
//! 95da8ca (MIT OR Apache-2.0). Their independent verification is recorded in
//! the research notes and in `crates/bcpack/README.md`.

mod bc1;
mod bc7;
mod rans;
#[rustfmt::skip]
mod tables;

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

/// A BCPack failure. The payload is a stable diagnostic, not a game value.
#[derive(Debug)]
pub enum Error {
    /// The chunk, its declared output length, or a table dependency is not
    /// consistent with the format.
    Invalid(String),
    /// The caller asked to stop.
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Invalid(reason) => f.write_str(reason),
            Error::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {}

/// The block-compressed families this crate reconstructs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Bc1,
    Bc7,
}

impl Codec {
    /// Bytes of one unpacked block.
    pub const fn block_bytes(self) -> usize {
        match self {
            Codec::Bc1 => 8,
            Codec::Bc7 => 16,
        }
    }

    /// Symbols every lane emits per block (one per 8 unpacked bytes).
    pub const fn symbols_per_block(self) -> usize {
        self.block_bytes() / 8
    }

    /// Verilog `alphabet_bits` (symbol width minus one) of every lane.
    pub const fn alphabet_bits(self) -> &'static [u8] {
        match self {
            Codec::Bc1 => &[7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7],
            Codec::Bc7 => &[3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4],
        }
    }
}

/// Decode one BCPack chunk to `output_len` bytes of BCn blocks in stream order.
///
/// `output_len` is the block allocation the container declares (the RDS5
/// block's virtual length), not a length stored in the BCPack stream. The
/// function refuses a length that does not contain whole blocks, a stream that
/// does not consume exactly its bytes, any lane count mismatch, and any
/// reconstruction that would need an unestablished table entry.
pub fn decode(
    codec: Codec,
    chunk: &[u8],
    output_len: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, Error> {
    let block = codec.block_bytes();
    if output_len == 0 || !output_len.is_multiple_of(block) {
        return Err(Error::Invalid(format!(
            "{} output length {output_len} does not contain whole {block}-byte blocks",
            match codec {
                Codec::Bc1 => "BC1",
                Codec::Bc7 => "BC7",
            }
        )));
    }
    if chunk.is_empty() {
        return Err(Error::Invalid("the BCPack chunk is empty".into()));
    }
    let blocks = output_len / block;
    let lanes = rans::decode_chunk(
        chunk,
        codec.alphabet_bits(),
        blocks,
        codec.symbols_per_block(),
        cancel,
    )?;
    if codec == Codec::Bc7
        && lanes
            .get(15)
            .is_some_and(|lane| lane.iter().skip(1).step_by(2).any(|value| value & 16 != 0))
    {
        return Err(Error::Invalid(
            "BC7 control has the reserved high bit set".into(),
        ));
    }
    let out = match codec {
        Codec::Bc1 => bc1::assemble(&lanes, blocks, cancel)?,
        Codec::Bc7 => bc7::assemble(&lanes, blocks, cancel)?,
    };
    if out.len() != output_len {
        return Err(Error::Invalid(format!(
            "reconstruction wrote {} bytes, expected {output_len}",
            out.len()
        )));
    }
    Ok(out)
}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

/// Zigzag code to signed value: 0, 1, 2, 3 -> 0, -1, 1, -2.
#[inline]
pub(crate) fn unzigzag(value: u16) -> i32 {
    let value = i32::from(value);
    if value & 1 != 0 {
        -((value + 1) >> 1)
    } else {
        value >> 1
    }
}

/// Zigzag residual as an unsigned value modulo `2^bits`.
#[inline]
pub(crate) fn residual(value: u16, bits: u8) -> u8 {
    (unzigzag(value) & ((1i32 << bits) - 1)) as u8
}

#[cfg(test)]
mod tests;
