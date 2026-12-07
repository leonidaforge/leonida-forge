//! BC6H reconstruction: sixteen lanes to stored-order 16-byte blocks.
//!
//! The block mode and partition come from lane 15. Endpoints are four
//! left-aligned predictor fields per channel; indices are signed four-bit
//! position predictors. Both are residuals over a zero state, an earlier block
//! or a preset entry. Modes 10 to 13 are the two-region modes that carry no
//! partition index and derive two endpoint fields from the first two.

use std::sync::atomic::AtomicBool;

use crate::tables::{
    BC6H_BITS, BC6H_ENDPOINTS, BC6H_INDICES, BC6H_OPS, BC6H_PARTITIONS, BC6H_PREFIX,
};
use crate::{Error, check_cancel, deinterleave, interleave};

#[derive(Clone, Copy, Default)]
struct State {
    endpoints: [[u16; 4]; 3],
    indices: [i16; 16],
}

#[inline]
fn merge(a: u16, b: u16) -> u16 {
    let mut out = 0u16;
    for k in 0..8 {
        out |= ((a >> k) & 1) << (2 * k);
        out |= ((b >> k) & 1) << (2 * k + 1);
    }
    out
}

#[inline]
fn references(distance: u8, index: u8) -> (usize, usize) {
    let delta = crate::unzigzag(u16::from(distance));
    (
        ((i32::from(index) + delta) & 0xFF) as usize,
        usize::from(index),
    )
}

#[inline]
fn predictor_add(prior: u16, delta: i32, shift: u32) -> u16 {
    prior.wrapping_add((delta << shift) as u16) & (u16::MAX << shift)
}

fn pack(mode: usize, partition: u8, state: &State) -> Result<[u8; 16], Error> {
    let bits = &BC6H_BITS;
    let mut fields = [[0u16; 4]; 3];
    for (channel, row) in fields.iter_mut().enumerate() {
        for (endpoint, value) in row.iter_mut().enumerate() {
            let index = if endpoint == 0 { 0 } else { channel + 1 };
            *value = (state.endpoints[channel][endpoint] ^ 0x8000) >> (16 - bits[index][mode]);
        }
    }
    let mut word = u128::from(BC6H_PREFIX[mode]);
    let mut at = if mode < 2 { 2usize } else { 5usize };
    for operation in BC6H_OPS[mode] {
        let value = if operation[0] == 3 {
            u16::from(partition)
        } else {
            fields[usize::from(operation[0])][usize::from(operation[1])] >> operation[4]
        };
        let count = usize::from(operation[3]);
        word |= u128::from(value & ((1u16 << count) - 1)) << at;
        at += count;
    }
    let width = if mode >= 10 { 4 } else { 3 };
    for (pixel, &value) in state.indices.iter().enumerate() {
        if !(-8..=7).contains(&value) {
            return Err(Error::Invalid(format!(
                "BC6H index predictor {value} is outside -8..=7"
            )));
        }
        let anchor = if mode >= 10 {
            pixel == 0
        } else {
            BC6H_PARTITIONS[usize::from(partition)][pixel] & 0x80 != 0
        };
        let count = width - usize::from(anchor);
        let code = ((value >> (4 - width)) + (1 << (width - 1))) as u16;
        word |= u128::from(code & ((1u16 << count) - 1)) << at;
        at += count;
    }
    if at != 128 {
        return Err(Error::Invalid(format!(
            "BC6H mode {mode} packed {at} bits, expected 128"
        )));
    }
    Ok(word.to_le_bytes())
}

pub(crate) fn assemble(
    lanes: &[Vec<u16>],
    blocks: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, Error> {
    if lanes.len() != 16 {
        return Err(Error::Invalid(format!(
            "BC6H needs 16 lanes, got {}",
            lanes.len()
        )));
    }
    let expected = blocks
        .checked_mul(2)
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
    out.try_reserve_exact(blocks * 16)
        .map_err(|err| Error::Invalid(format!("cannot hold {blocks} BC6H blocks ({err})")))?;
    out.resize(blocks * 16, 0);
    let mut ring = [State::default(); 256];
    for block in 0..blocks {
        if block % 4096 == 0 {
            check_cancel(cancel)?;
        }
        let at = 2 * block;
        let control = lanes[15][at] | lanes[15][at + 1] << 5;
        let mode = usize::from((control & 31) as u8);
        let partition = (control >> 5) as u8;
        if mode >= 14 || partition >= 32 || (mode >= 10 && partition != 0) {
            return Err(Error::Invalid(format!(
                "block {block}: BC6H control {control} is not defined"
            )));
        }
        let index_code = interleave(lanes[1][at], lanes[1][at + 1]);
        let distance = interleave(lanes[0][at], lanes[0][at + 1]);
        let (endpoint_ref, index_ref) = references(distance, index_code);
        let endpoint_prior = if endpoint_ref != 0 && endpoint_ref <= block {
            ring[(block - endpoint_ref) & 0xFF].endpoints
        } else {
            let slot = endpoint_ref.saturating_sub(block);
            BC6H_ENDPOINTS
                .get(slot)
                .copied()
                .ok_or_else(|| Error::Invalid(format!("BC6H endpoint preset {slot} missing")))?
        };
        let index_prior = if index_ref != 0 && index_ref <= block {
            ring[(block - index_ref) & 0xFF].indices
        } else {
            let slot = index_ref.saturating_sub(block);
            BC6H_INDICES
                .get(slot)
                .copied()
                .ok_or_else(|| Error::Invalid(format!("BC6H index preset {slot} missing")))?
        };
        let mut state = State::default();
        for channel in 0..3 {
            let shift0 = 16 - BC6H_BITS[0][mode];
            let shift1 = 16 - BC6H_BITS[channel + 1][mode];
            let deltas = [
                crate::unzigzag(merge(lanes[2 + channel][at], lanes[2 + channel][at + 1])),
                crate::unzigzag(merge(lanes[5 + channel][at], lanes[5 + channel][at + 1])),
                crate::unzigzag(lanes[8 + channel][at]),
                crate::unzigzag(lanes[8 + channel][at + 1]),
            ];
            for (endpoint, value) in state.endpoints[channel].iter_mut().enumerate() {
                let shift = if endpoint == 0 { shift0 } else { shift1 };
                *value = predictor_add(
                    endpoint_prior[channel][endpoint],
                    deltas[endpoint],
                    u32::from(shift),
                );
            }
            if mode >= 10 {
                state.endpoints[channel][2] =
                    (((state.endpoints[channel][0] as i16 as i32) >> shift0) << shift1) as u16;
                state.endpoints[channel][3] = state.endpoints[channel][1];
            }
        }
        let width = if mode >= 10 { 4u32 } else { 3u32 };
        for y in 0..4 {
            for half in 0..2 {
                let (even, odd) = deinterleave(lanes[11 + y][at + half] as u8);
                let parts = if y < 3 { [odd, even] } else { [even, odd] };
                for (k, part) in parts.into_iter().enumerate() {
                    let pixel = 4 * y + 2 * half + k;
                    let value =
                        i32::from(index_prior[pixel] >> (4 - width)) + crate::unzigzag(part);
                    let wrap =
                        ((value + (1 << (width - 1))) & ((1 << width) - 1)) - (1 << (width - 1));
                    state.indices[pixel] = (wrap << (4 - width)) as i16;
                }
            }
        }
        let packed = pack(mode, partition, &state)?;
        out[block * 16..block * 16 + 16].copy_from_slice(&packed);
        ring[block & 0xFF] = state;
    }
    Ok(out)
}
