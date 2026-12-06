//! BC7 reconstruction: sixteen lane symbols to one BC7 block per record.
//!
//! Two symbols (E, O) per lane and block. Lanes 0 and 1 hold the endpoint and
//! index references, lanes 2-10 the endpoint residuals, lanes 11-14 the two
//! index sets and lane 15 the control code. The control selects the BC7 mode,
//! partition, rotation and index selection; the endpoint and index references
//! point at an earlier block of this chunk or at one of the 255 dictionary
//! entries that stand for blocks before the chunk.

use std::sync::atomic::AtomicBool;

use crate::tables::{BC7_CONTROL_INDEX, BC7_CONTROLS, BC7_DICTIONARY};
use crate::{Error, check_cancel, residual};

/// One preset block from before the chunk: 24 endpoint bytes and 32 index
/// nibbles, both top-aligned. Every bundled entry establishes one subset.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bc7Entry {
    pub ep: [u8; 24],
    pub ix: [u8; 32],
}

const SUBSETS: [u8; 8] = [3, 2, 3, 2, 1, 1, 1, 2];
const CHANNEL_BITS: [[u8; 4]; 8] = [
    [4, 4, 4, 0],
    [6, 6, 6, 0],
    [5, 5, 5, 0],
    [7, 7, 7, 0],
    [5, 5, 5, 6],
    [7, 7, 7, 8],
    [7, 7, 7, 7],
    [5, 5, 5, 5],
];
const INDEX_BITS: [[u8; 2]; 8] = [
    [3, 0],
    [3, 0],
    [2, 0],
    [2, 0],
    [3, 2],
    [2, 2],
    [4, 0],
    [2, 0],
];
const PARTITION_BITS: [u8; 8] = [4, 6, 6, 6, 0, 0, 0, 6];

const ANCHOR_2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];
const ANCHOR_3A: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];
const ANCHOR_3B: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

const INDEX_LANES: [[usize; 4]; 2] = [[11, 12, 13, 14], [6, 7, 8, 10]];

#[derive(Clone, Copy, Debug, Default)]
struct Control {
    mode: u8,
    partition: u8,
    rotation: u8,
    index_selection: u8,
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    subsets: u8,
    ep: [[u8; 8]; 3],
    ix: [[u8; 16]; 2],
}

#[inline]
fn control(code: usize) -> Option<Control> {
    let index = *BC7_CONTROL_INDEX.get(code)?;
    if index == 0xFFFF {
        return None;
    }
    let value = BC7_CONTROLS[index as usize];
    Some(Control {
        mode: value[0],
        partition: value[1],
        rotation: value[2],
        index_selection: value[3],
    })
}

impl Control {
    #[inline]
    fn subsets(self) -> usize {
        SUBSETS[self.mode as usize] as usize
    }

    #[inline]
    fn has_pbits(self) -> bool {
        matches!(self.mode, 0 | 1 | 3 | 6 | 7)
    }

    #[inline]
    fn precision(self) -> [u8; 4] {
        let mut p = CHANNEL_BITS[self.mode as usize];
        if self.rotation != 0 {
            p.swap(3, self.rotation as usize - 1);
        } else if self.has_pbits() {
            p[0] += 1;
        }
        p
    }

    #[inline]
    fn index_bits(self) -> [u8; 2] {
        INDEX_BITS[self.mode as usize]
    }

    #[inline]
    fn anchors(self) -> u16 {
        let part = self.partition as usize & 63;
        match self.subsets() {
            2 => 1 | (1 << ANCHOR_2[part]),
            3 => 1 | (1 << ANCHOR_3A[part]) | (1 << ANCHOR_3B[part]),
            _ => 1,
        }
    }
}

#[inline]
fn interleave(even: u16, odd: u16) -> u8 {
    let mut out = 0u8;
    for k in 0..4 {
        out |= (((even >> k) & 1) as u8) << (2 * k);
        out |= (((odd >> k) & 1) as u8) << (2 * k + 1);
    }
    out
}

#[inline]
fn deinterleave(value: u8) -> (u16, u16) {
    let (mut even, mut odd) = (0u16, 0u16);
    for k in 0..4 {
        even |= u16::from((value >> (2 * k)) & 1) << k;
        odd |= u16::from((value >> (2 * k + 1)) & 1) << k;
    }
    (even, odd)
}

#[inline]
fn endpoint_lane(subsets: usize, row: usize, channel: usize) -> Option<usize> {
    match (row, channel) {
        (0, 3) | (1, 3) if subsets == 3 => None,
        (0, c) => Some(2 + c),
        (1, c) => Some(6 + c),
        (2, 0) => Some(10),
        (2, 1) if subsets == 3 => Some(5),
        (2, 2) if subsets == 3 => Some(9),
        _ => None,
    }
}

#[inline]
fn index_pair(symbol: u16, row: usize) -> (u16, u16) {
    let (even, odd) = deinterleave(symbol as u8);
    if row < 3 { (odd, even) } else { (even, odd) }
}

#[inline]
fn channel_order(rotation: u8) -> [usize; 4] {
    let mut order = [0, 1, 2, 3];
    if rotation != 0 {
        order.swap(3, rotation as usize - 1);
    }
    order
}

fn dictionary_state(entry: &Bc7Entry) -> State {
    let mut state = State {
        subsets: 1,
        ..State::default()
    };
    state.ep[0].copy_from_slice(&entry.ep[..8]);
    state.ix[0].copy_from_slice(&entry.ix[..16]);
    state.ix[1].copy_from_slice(&entry.ix[16..32]);
    state
}

/// The state a reference points at: zero, an earlier block, or a dictionary
/// entry.
fn source_state(block: usize, reference: usize, history: &[State; 256]) -> Result<State, Error> {
    if reference == 0 {
        return Ok(State::default());
    }
    if reference <= block {
        return Ok(history[(block - reference) & 0xFF]);
    }
    let entry = reference - block - 1;
    let entry = BC7_DICTIONARY
        .get(entry)
        .ok_or_else(|| Error::Invalid(format!("BC7 dictionary entry {entry} is outside 255")))?;
    Ok(dictionary_state(entry))
}

fn apply(
    control: Control,
    lanes: &[Vec<u16>],
    block: usize,
    endpoint_source: &State,
    index_source: &State,
) -> State {
    let subsets = control.subsets();
    let precision = control.precision();
    let mut state = State {
        subsets: subsets as u8,
        ..State::default()
    };
    let common = subsets.min(endpoint_source.subsets as usize);
    for (channel, &bits) in precision.iter().enumerate() {
        if bits == 0 {
            continue;
        }
        for row in 0..subsets {
            let from = if row < common { row } else { 0 };
            let lane = endpoint_lane(subsets, row, channel);
            for e in 0..2 {
                let column = 2 * channel + e;
                let code = lane.map_or(0, |index| lanes[index][2 * block + e]);
                let base = endpoint_source.ep[from][column] >> (8 - bits);
                let mask = if bits == 8 { 0xFF } else { (1u8 << bits) - 1 };
                let value = base.wrapping_add(residual(code, bits)) & mask;
                state.ep[row][column] = value << (8 - bits);
            }
        }
    }
    let index_bits = control.index_bits();
    for set in 0..2 {
        let bits = index_bits[set];
        if bits == 0 {
            continue;
        }
        for (row, &lane) in INDEX_LANES[set].iter().enumerate() {
            for half in 0..2 {
                let symbol = lanes[lane][2 * block + half];
                let (left, right) = index_pair(symbol, row);
                for (h, code) in [left, right].into_iter().enumerate() {
                    let pixel = 4 * row + 2 * half + h;
                    let base = index_source.ix[set][pixel] >> (4 - bits);
                    let value = (base.wrapping_add(residual(code, bits))) & ((1u8 << bits) - 1);
                    state.ix[set][pixel] = value << (4 - bits);
                }
            }
        }
    }
    state
}

struct Bits {
    value: u128,
    at: u32,
}

impl Bits {
    #[inline]
    fn put(&mut self, value: u32, count: u32) {
        if count > 0 && self.at < 128 {
            self.value |= (u128::from(value) & ((1u128 << count) - 1)) << self.at;
        }
        self.at += count;
    }
}

fn pack(control: Control, state: &State, out: &mut [u8]) {
    let mode = u32::from(control.mode);
    let subsets = control.subsets();
    let precision = control.precision();
    let mut bits = Bits { value: 0, at: 0 };
    bits.put(1 << mode, mode + 1);
    bits.put(
        u32::from(control.partition),
        u32::from(PARTITION_BITS[control.mode as usize]),
    );
    if matches!(control.mode, 4 | 5) {
        bits.put(u32::from(control.rotation), 2);
    }
    if control.mode == 4 {
        bits.put(u32::from(control.index_selection), 1);
    }
    let field = |row: usize, column: usize, width: u8| -> u32 {
        u32::from(state.ep[row][column] >> (8 - width))
    };
    for channel in channel_order(control.rotation) {
        let width = precision[channel];
        if width == 0 {
            continue;
        }
        let drop = u32::from(channel == 0 && control.has_pbits());
        for e in 0..2 * subsets {
            bits.put(
                field(e / 2, 2 * channel + e % 2, width) >> drop,
                u32::from(width) - drop,
            );
        }
    }
    if control.mode == 1 {
        for row in 0..subsets {
            bits.put(field(row, 0, precision[0]) & 1, 1);
        }
    } else if control.has_pbits() {
        for e in 0..2 * subsets {
            bits.put(field(e / 2, e % 2, precision[0]) & 1, 1);
        }
    }
    let anchors = control.anchors();
    let index_bits = control.index_bits();
    let mut set = |set: usize| {
        let width = u32::from(index_bits[set]);
        for (pixel, &value) in state.ix[set].iter().enumerate() {
            let count = width - u32::from((anchors >> pixel) & 1);
            bits.put(u32::from(value >> (4 - index_bits[set])), count);
        }
    };
    match control.mode {
        4 => {
            set(1);
            set(0);
        }
        5 => {
            set(0);
            set(1);
        }
        _ => set(0),
    }
    out.copy_from_slice(&bits.value.to_le_bytes());
}

/// Assemble `blocks` BC7 blocks, in stream order, from the sixteen lane
/// symbol streams.
pub(crate) fn assemble(
    lanes: &[Vec<u16>],
    blocks: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, Error> {
    if lanes.len() != 16 {
        return Err(Error::Invalid(format!(
            "BC7 needs 16 lanes, got {}",
            lanes.len()
        )));
    }
    for (index, lane) in lanes.iter().enumerate() {
        if lane.len() != blocks * 2 {
            return Err(Error::Invalid(format!(
                "BC7 lane {index} has {} symbols, expected {}",
                lane.len(),
                blocks * 2
            )));
        }
    }
    let mut out = Vec::new();
    out.try_reserve_exact(blocks * 16)
        .map_err(|err| Error::Invalid(format!("cannot hold {blocks} BC7 blocks ({err})")))?;
    out.resize(blocks * 16, 0);
    let mut history = [State::default(); 256];
    for i in 0..blocks {
        if i % 4096 == 0 {
            check_cancel(cancel)?;
        }
        let endpoint_code = interleave(lanes[0][2 * i], lanes[0][2 * i + 1]);
        let index_code = interleave(lanes[1][2 * i], lanes[1][2 * i + 1]);
        let endpoint_reference =
            ((i32::from(index_code) + crate::unzigzag(u16::from(endpoint_code))) & 0xFF) as usize;
        let index_reference = usize::from(index_code);
        let code =
            (usize::from(lanes[15][2 * i + 1] & 15) << 5) | usize::from(lanes[15][2 * i] & 31);
        let control = control(code).ok_or_else(|| {
            Error::Invalid(format!(
                "block {i}: BC7 control code {code} is not in the table"
            ))
        })?;
        let endpoint_source = source_state(i, endpoint_reference, &history)?;
        let index_source = source_state(i, index_reference, &history)?;
        let state = apply(control, lanes, i, &endpoint_source, &index_source);
        pack(control, &state, &mut out[i * 16..i * 16 + 16]);
        history[i & 0xFF] = state;
    }
    Ok(out)
}
