//! BCPack (Xbox Series MDU) decoding to BCn block bytes.
//!
//! The block bytes are stored in the chunk's stream order, which is the
//! Gfx10 tile order of a texture; detiling stays the caller's step. BC1, BC3,
//! BC4, BC5, BC6H and BC7 reconstruction is implemented here. A chunk whose
//! reconstruction needs a constant the bundled set does not establish is
//! refused, never zero-filled.
//!
//! The fixed format constants live in [`tables`], separated by family. They are
//! used under the project BCPack constants exception and their attribution is
//! in `THIRD_PARTY_NOTICES.md`. Their independent derivation and native
//! bit-exact verification remain open research items.

mod bc1;
mod bc6h;
mod bc7;
mod bcn;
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
    Bc3,
    Bc4,
    Bc5,
    Bc6h,
    Bc7,
}

impl Codec {
    /// The family name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Codec::Bc1 => "BC1",
            Codec::Bc3 => "BC3",
            Codec::Bc4 => "BC4",
            Codec::Bc5 => "BC5",
            Codec::Bc6h => "BC6H",
            Codec::Bc7 => "BC7",
        }
    }

    /// Bytes of one unpacked block.
    pub const fn block_bytes(self) -> usize {
        match self {
            Codec::Bc1 | Codec::Bc4 => 8,
            Codec::Bc3 | Codec::Bc5 | Codec::Bc6h | Codec::Bc7 => 16,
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
            Codec::Bc3 => &[3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7],
            Codec::Bc4 => &[7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5],
            Codec::Bc5 => &[3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5],
            Codec::Bc6h => &[3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4],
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
            codec.name()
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
    for (index, (lane, &bits)) in lanes.iter().zip(codec.alphabet_bits()).enumerate() {
        let limit = 1u16 << (u32::from(bits) + 1);
        if lane.iter().any(|&value| value >= limit) {
            return Err(Error::Invalid(format!(
                "lane {index} produced a symbol outside its {} alphabet",
                limit - 1
            )));
        }
    }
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
        Codec::Bc3 => bcn::assemble(bcn::Family::Bc3, &lanes, blocks, cancel)?,
        Codec::Bc4 => bcn::assemble(bcn::Family::Bc4, &lanes, blocks, cancel)?,
        Codec::Bc5 => bcn::assemble(bcn::Family::Bc5, &lanes, blocks, cancel)?,
        Codec::Bc6h => bc6h::assemble(&lanes, blocks, cancel)?,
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

/// Two 4-bit values as one byte: `even` on bits 0, 2, 4, 6 and `odd` on bits
/// 1, 3, 5, 7.
#[inline]
pub(crate) fn interleave(even: u16, odd: u16) -> u8 {
    let mut out = 0u8;
    for k in 0..4 {
        out |= (((even >> k) & 1) as u8) << (2 * k);
        out |= (((odd >> k) & 1) as u8) << (2 * k + 1);
    }
    out
}

/// The even-bit and odd-bit nibbles of a byte (inverse of [`interleave`]).
#[inline]
pub(crate) fn deinterleave(value: u8) -> (u16, u16) {
    let (mut even, mut odd) = (0u16, 0u16);
    for k in 0..4 {
        even |= u16::from((value >> (2 * k)) & 1) << k;
        odd |= u16::from((value >> (2 * k + 1)) & 1) << k;
    }
    (even, odd)
}

#[cfg(test)]
mod tests;
