//! BC3, BC4 and BC5 reconstruction: lane symbols to stored-order blocks.
//!
//! The three families share one prediction model. A block state holds endpoint
//! fields and per-pixel index positions. The endpoint reference and the index
//! reference each resolve to zero, an earlier block or a preset entry. Lane
//! symbols are zigzag residuals for endpoints and table-ranked residuals for
//! indices; both are added to the reference modulo the field width.
//!
//! Alpha endpoints and positions use the BC4 line: position 0 is endpoint 0,
//! position 7 is endpoint 1, and the stored 3-bit codes are 0, 2, 3, 4, 5, 6,
//! 7, 1. BC3 colour uses the BC1 line: positions 0..3 are stored codes 0, 2, 3,
//! 1. Alpha endpoints are stored XOR 0x80 so that the zero state is 128.

use std::sync::atomic::AtomicBool;

use crate::tables::{
    BC3_DICTIONARY, BC3_PAIRS, BC3_QUADS, BC4_DICTIONARY, BC4_PAIRS, BC5_DICTIONARY, BC5_PAIRS,
    BcnEntry,
};
use crate::{Error, check_cancel, interleave, residual};

/// Which of the three block families a chunk carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    Bc3,
    Bc4,
    Bc5,
}

pub(crate) const ALPHA_CODE: [u8; 8] = [0, 2, 3, 4, 5, 6, 7, 1];
pub(crate) const COLOUR_CODE: [u8; 4] = [0, 2, 3, 1];

#[derive(Clone, Copy, Default)]
struct State {
    ep: [u8; 8],
    ix: [u8; 32],
}

struct Tables {
    pairs: &'static [[u8; 2]; 64],
    quads: Option<&'static [[u8; 4]; 256]>,
    dictionary: &'static [BcnEntry],
    ep_mask: [u8; 8],
    alpha_ix: usize,
    colour_ix: usize,
    block_bytes: usize,
    symbols_per_block: usize,
}

fn tables(family: Family) -> Tables {
    match family {
        Family::Bc3 => Tables {
            pairs: &BC3_PAIRS,
            quads: Some(&BC3_QUADS),
            dictionary: &BC3_DICTIONARY,
            ep_mask: [0xFF, 0xFF, 0x1F, 0x3F, 0x1F, 0x1F, 0x3F, 0x1F],
            alpha_ix: 16,
            colour_ix: 16,
            block_bytes: 16,
            symbols_per_block: 2,
        },
        Family::Bc4 => Tables {
            pairs: &BC4_PAIRS,
            quads: None,
            dictionary: &BC4_DICTIONARY,
            ep_mask: [0xFF, 0xFF, 0, 0, 0, 0, 0, 0],
            alpha_ix: 16,
            colour_ix: 0,
            block_bytes: 8,
            symbols_per_block: 1,
        },
        Family::Bc5 => Tables {
            pairs: &BC5_PAIRS,
            quads: None,
            dictionary: &BC5_DICTIONARY,
            ep_mask: [0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0],
            alpha_ix: 32,
            colour_ix: 0,
            block_bytes: 16,
            symbols_per_block: 2,
        },
    }
}

#[inline]
fn pair(state: &mut State, pairs: &[[u8; 2]; 64], base: usize, k: usize, symbol: u16) {
    let entry = pairs[usize::from(symbol) & 63];
    state.ix[base + 2 * k] = entry[0];
    state.ix[base + 2 * k + 1] = entry[1];
}

#[inline]
fn references(distance: u8, index: u8) -> (usize, usize) {
    let delta = crate::unzigzag(u16::from(distance));
    (
        ((i32::from(index) + delta) & 0xFF) as usize,
        usize::from(index),
    )
}

fn resolve(
    block: usize,
    reference: usize,
    ring: &[State; 256],
    dictionary: &[BcnEntry],
) -> Result<State, Error> {
    if reference == 0 {
        return Ok(State::default());
    }
    if reference <= block {
        return Ok(ring[(block - reference) & 0xFF]);
    }
    let slot = reference - block - 1;
    let entry = dictionary.get(slot).ok_or_else(|| {
        Error::Invalid(format!(
            "block {block} needs preset entry {slot}, which is not established"
        ))
    })?;
    Ok(State {
        ep: entry.ep,
        ix: entry.ix,
    })
}

fn record(
    family: Family,
    lanes: &[Vec<u16>],
    block: usize,
    tables: &Tables,
    state: &mut State,
) -> (usize, usize) {
    match family {
        Family::Bc4 => {
            let (endpoint, index) = references(lanes[0][block] as u8, lanes[1][block] as u8);
            state.ep[0] = residual(lanes[2][block], 8);
            state.ep[1] = residual(lanes[3][block], 8);
            for k in 0..8 {
                pair(state, tables.pairs, 0, k, lanes[4 + k][block]);
            }
            (endpoint, index)
        }
        Family::Bc5 => {
            let at = 2 * block;
            let (endpoint, index) = references(
                interleave(lanes[0][at], lanes[0][at + 1]),
                interleave(lanes[1][at], lanes[1][at + 1]),
            );
            for c in 0..2 {
                state.ep[2 * c] = residual(lanes[2 + c][at], 8);
                state.ep[2 * c + 1] = residual(lanes[2 + c][at + 1], 8);
                for l in 0..4 {
                    pair(state, tables.pairs, 16 * c, 2 * l, lanes[4 + 4 * c + l][at]);
                    pair(
                        state,
                        tables.pairs,
                        16 * c,
                        2 * l + 1,
                        lanes[4 + 4 * c + l][at + 1],
                    );
                }
            }
            (endpoint, index)
        }
        Family::Bc3 => {
            let at = 2 * block;
            let (endpoint, index) = references(
                interleave(lanes[0][at], lanes[0][at + 1]),
                interleave(lanes[1][at], lanes[1][at + 1]),
            );
            state.ep[0] = residual(lanes[2][at], 8);
            state.ep[1] = residual(lanes[2][at + 1], 8);
            for l in 0..4 {
                pair(state, tables.pairs, 0, 2 * l, lanes[3 + l][at]);
                pair(state, tables.pairs, 0, 2 * l + 1, lanes[3 + l][at + 1]);
            }
            for c in 0..3 {
                let width = [5, 6, 5][c];
                state.ep[2 + c] = residual(lanes[7 + c][at], width);
                state.ep[5 + c] = residual(lanes[7 + c][at + 1], width);
            }
            let quads = tables.quads.expect("BC3 carries the colour quadrant table");
            let symbols = [
                lanes[10][at],
                lanes[10][at + 1],
                lanes[11][at],
                lanes[11][at + 1],
            ];
            for (q, symbol) in symbols.into_iter().enumerate() {
                let entry = quads[usize::from(symbol) & 255];
                let (ox, oy) = ((q & 1) * 2, (q >> 1) * 2);
                for (k, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
                    state.ix[16 + 4 * (oy + dy) + ox + dx] = entry[k];
                }
            }
            (endpoint, index)
        }
    }
}

fn pack_alpha(e0: u8, e1: u8, positions: &[u8], out: &mut [u8]) {
    let mut value = u64::from(e0 ^ 0x80) | u64::from(e1 ^ 0x80) << 8;
    for (pixel, &position) in positions.iter().take(16).enumerate() {
        value |= u64::from(ALPHA_CODE[usize::from(position) & 7]) << (16 + 3 * pixel);
    }
    out[..8].copy_from_slice(&value.to_le_bytes());
}

fn pack_colour(fields: &[u8], positions: &[u8], out: &mut [u8]) {
    let c0 = u16::from(fields[0]) << 11 | u16::from(fields[1]) << 5 | u16::from(fields[2]);
    let c1 = u16::from(fields[3]) << 11 | u16::from(fields[4]) << 5 | u16::from(fields[5]);
    let mut word = 0u32;
    for (pixel, &position) in positions.iter().take(16).enumerate() {
        word |= u32::from(COLOUR_CODE[usize::from(position) & 3]) << (2 * pixel);
    }
    out[..2].copy_from_slice(&c0.to_le_bytes());
    out[2..4].copy_from_slice(&c1.to_le_bytes());
    out[4..8].copy_from_slice(&word.to_le_bytes());
}

pub(crate) fn assemble(
    family: Family,
    lanes: &[Vec<u16>],
    blocks: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, Error> {
    let tables = tables(family);
    if lanes.len() != 12 {
        return Err(Error::Invalid(format!(
            "BC3/BC4/BC5 need 12 lanes, got {}",
            lanes.len()
        )));
    }
    let expected = blocks
        .checked_mul(tables.symbols_per_block)
        .ok_or_else(|| Error::Invalid("the symbol count overflows".into()))?;
    for (index, lane) in lanes.iter().enumerate() {
        if lane.len() != expected {
            return Err(Error::Invalid(format!(
                "lane {index} has {} symbols, expected {expected}",
                lane.len()
            )));
        }
    }
    let mut out = Vec::new();
    out.try_reserve_exact(blocks * tables.block_bytes)
        .map_err(|err| {
            Error::Invalid(format!(
                "cannot hold {blocks} blocks of {} bytes ({err})",
                tables.block_bytes
            ))
        })?;
    out.resize(blocks * tables.block_bytes, 0);
    let mut ring = [State::default(); 256];
    for block in 0..blocks {
        if block % 4096 == 0 {
            check_cancel(cancel)?;
        }
        let mut state = State::default();
        let (endpoint_ref, index_ref) = record(family, lanes, block, &tables, &mut state);
        let endpoint_base = resolve(block, endpoint_ref, &ring, tables.dictionary)?;
        let index_base = resolve(block, index_ref, &ring, tables.dictionary)?;
        for k in 0..8 {
            let mask = u16::from(tables.ep_mask[k]);
            if mask != 0 {
                state.ep[k] =
                    ((u16::from(state.ep[k]) + u16::from(endpoint_base.ep[k])) & mask) as u8;
            }
        }
        for p in 0..(tables.alpha_ix + tables.colour_ix) {
            let modulus = if p < tables.alpha_ix { 7 } else { 3 };
            state.ix[p] = (state.ix[p] + index_base.ix[p]) & modulus;
        }
        let at = block * tables.block_bytes;
        match family {
            Family::Bc4 => pack_alpha(
                state.ep[0],
                state.ep[1],
                &state.ix[..16],
                &mut out[at..at + 8],
            ),
            Family::Bc5 => {
                pack_alpha(
                    state.ep[0],
                    state.ep[1],
                    &state.ix[..16],
                    &mut out[at..at + 8],
                );
                pack_alpha(
                    state.ep[2],
                    state.ep[3],
                    &state.ix[16..],
                    &mut out[at + 8..at + 16],
                );
            }
            Family::Bc3 => {
                pack_alpha(
                    state.ep[0],
                    state.ep[1],
                    &state.ix[..16],
                    &mut out[at..at + 8],
                );
                pack_colour(&state.ep[2..8], &state.ix[16..], &mut out[at + 8..at + 16]);
            }
        }
        ring[block & 0xFF] = state;
    }
    Ok(out)
}
