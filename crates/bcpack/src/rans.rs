//! MDU rANS lane decoder and byte scheduler.
//!
//! This is a direct implementation of the independent Python model
//! (`analysis/bcpack-rea/entropy.py`), which was verified lane-for-lane
//! against the reference decoder on 65,536-block native BC1 bodies, including
//! the same clock count and negative controls. The probability tables come
//! from Microsoft's MIT-licensed `silicon-rans` Verilog.

use std::sync::atomic::AtomicBool;

use crate::Error;
use crate::check_cancel;
use crate::tables::{BASE_TABLE, FREQ_TABLE, RF_TABLE, RN_TABLE, RS_TABLE};

const L: u32 = 1 << 24;
const MASK32: u32 = 0xFFFF_FFFF;
const MAX_READS_PER_ROUND: usize = 8;

const IDLE: u8 = 0;
const HDR0: u8 = 1;
const HDR1: u8 = 2;
const HDR2: u8 = 3;
const PROCESSING: u8 = 4;
const DRAINING: u8 = 5;

struct Lane {
    alphabet_bits: u8,
    ctrl: u8,
    p0: u32,
    p1: u32,
    ib: u8,
    ib_full: bool,
    sym: u16,
    sym_full: bool,
    in_rem: u32,
    out_target: usize,
    out_rem: usize,
    eab: u8,
    q: u8,
    hdr3: bool,
    flush: bool,
    done: bool,
    go: bool,
    stall: bool,
    symbols: Vec<u16>,
    final_state: u32,
}

impl Lane {
    fn new(alphabet_bits: u8, target: usize) -> Result<Lane, Error> {
        let mut symbols = Vec::new();
        symbols
            .try_reserve_exact(target)
            .map_err(|err| Error::Invalid(format!("cannot hold {target} lane symbols ({err})")))?;
        Ok(Lane {
            alphabet_bits,
            ctrl: IDLE,
            p0: 0,
            p1: 0,
            ib: 0,
            ib_full: false,
            sym: 0,
            sym_full: false,
            in_rem: 0,
            out_target: target,
            out_rem: 0,
            eab: 0,
            q: 0,
            hdr3: false,
            flush: false,
            done: false,
            go: true,
            stall: false,
            symbols,
            final_state: 0,
        })
    }

    #[inline]
    fn need_byte(&self) -> bool {
        !self.ib_full
            && (matches!(self.ctrl, HDR0 | HDR1 | HDR2)
                || (self.ctrl == PROCESSING && self.in_rem > 0))
    }
}

#[inline]
fn segstart(seg: usize) -> u32 {
    if seg == 0 { 0 } else { 1 << (seg - 1) }
}

#[inline]
fn legal_end(state: u32) -> bool {
    state == L || state == (L >> 8) || state == (L >> 16)
}

fn decode_symbol(x: u32, eab: u8, q: u8) -> u16 {
    let bases = &BASE_TABLE[eab as usize][q as usize];
    let rf = &RF_TABLE[eab as usize][q as usize];
    let rs = &RS_TABLE[eab as usize][q as usize];
    let rn = &RN_TABLE[eab as usize][q as usize];
    let cf = x & 0xFFFF;
    let mut seg = 0usize;
    for k in (1..=9).rev() {
        if k as u8 - 1 <= eab && cf >= bases[k] {
            seg = k;
            break;
        }
    }
    let dist = cf.wrapping_sub(bases[seg]).wrapping_add(u32::from(rn[seg]));
    let steps = ((dist.wrapping_mul(rf[seg]) & MASK32) >> 15) >> rs[seg];
    segstart(seg).wrapping_add(steps) as u16
}

fn forward_state(sym: u16, x: u32, eab: u8, q: u8) -> u32 {
    let bases = &BASE_TABLE[eab as usize][q as usize];
    let freqs = &FREQ_TABLE[eab as usize][q as usize];
    let seg = (32 - u32::from(sym).leading_zeros()) as usize;
    let start = segstart(seg);
    let steps = u32::from(sym).wrapping_sub(start);
    let cfa = bases[seg].wrapping_add(freqs[seg].wrapping_mul(steps)) & 0xFFFF;
    let (f, c) = if cfa == 0 {
        (freqs[seg].wrapping_sub(1), 1u32)
    } else {
        (freqs[seg], cfa)
    };
    let value = u64::from(f)
        .wrapping_mul(u64::from(x >> 16))
        .wrapping_add(u64::from(x & 0xFFFF))
        .wrapping_sub(u64::from(c));
    (value & u64::from(MASK32)) as u32
}

/// One phase-1 step for one lane. Returns a diagnostic on failure.
fn phase1(index: usize, lane: &mut Lane, clock: usize) -> Result<(), Error> {
    let _ = clock;
    if lane.ctrl == IDLE {
        if lane.go {
            lane.go = false;
            lane.ctrl = HDR0;
            lane.out_rem = lane.out_target;
            lane.p0 = 0;
            lane.p1 = 0;
        }
        return Ok(());
    }
    if lane.ctrl == HDR0 {
        if !lane.ib_full {
            return Ok(());
        }
        let header = lane.ib;
        lane.ib_full = false;
        lane.in_rem = 0;
        lane.ctrl = HDR1;
        lane.q = header & 0x0F;
        lane.hdr3 = (header >> 5) & 1 != 0;
        lane.flush = (header >> 4) & 1 != 0;
        let eab = (u16::from(lane.alphabet_bits).wrapping_sub(u16::from(header >> 6))) & 15;
        lane.eab = eab.min(9) as u8;
        if lane.eab > 8 {
            return Err(Error::Invalid(format!(
                "lane {index}: fragment header selects alphabet index {}",
                lane.eab
            )));
        }
        return Ok(());
    }
    if lane.ctrl == HDR1 {
        if !lane.ib_full {
            return Ok(());
        }
        let value = u32::from(lane.ib);
        lane.ib_full = false;
        if lane.hdr3 {
            lane.in_rem = value;
            lane.ctrl = HDR2;
        } else {
            lane.in_rem = value + 1;
            lane.ctrl = PROCESSING;
        }
        return Ok(());
    }
    if lane.ctrl == HDR2 {
        if !lane.ib_full {
            return Ok(());
        }
        let value = u32::from(lane.ib);
        lane.ib_full = false;
        lane.in_rem = ((value << 8) | (lane.in_rem & 0xFF)) + 257;
        lane.ctrl = PROCESSING;
        return Ok(());
    }

    // PROCESSING or DRAINING.
    let will = lane.ctrl == PROCESSING && lane.p0 < L && lane.in_rem > 0 && lane.ib_full;
    let x = if will {
        (((lane.p0 & 0x00FF_FFFF) << 8) | u32::from(lane.ib)) & MASK32
    } else {
        lane.p0
    };
    let produce = x > L && lane.out_rem > 0;
    if produce {
        lane.out_rem -= 1;
        lane.sym = decode_symbol(x, lane.eab, lane.q);
    }
    lane.p1 = x;
    lane.sym_full = produce;
    if lane.ctrl == PROCESSING {
        if will {
            lane.in_rem -= 1;
            lane.ib_full = false;
        }
        if lane.in_rem == 0 {
            if lane.out_rem > 0 {
                if x == L {
                    lane.ctrl = HDR0;
                    if lane.flush {
                        lane.p1 = 0;
                    }
                } else {
                    lane.ctrl = DRAINING;
                }
            } else {
                lane.done = true;
                lane.ctrl = IDLE;
                lane.final_state = if produce {
                    forward_state(lane.sym, x, lane.eab, lane.q)
                } else {
                    x
                };
            }
        }
    } else if x <= L {
        if lane.flush && !legal_end(x) {
            return Err(Error::Invalid(format!(
                "lane {index}: illegal end state {x:08x}"
            )));
        }
        if lane.out_rem > 0 {
            lane.ctrl = HDR0;
            if lane.flush {
                lane.p0 = 0;
                lane.p1 = 0;
            }
        } else {
            lane.ctrl = IDLE;
            lane.done = true;
            lane.final_state = if produce {
                forward_state(lane.sym, x, lane.eab, lane.q)
            } else {
                x
            };
        }
    }
    Ok(())
}

/// Run the multi-lane feeder over one chunk body and return each lane's
/// symbols. Every lane must produce exactly `blocks * symbols_per_block`
/// symbols, consume its share of the body, and end in a legal state.
pub(crate) fn decode_chunk(
    body: &[u8],
    widths: &[u8],
    blocks: usize,
    symbols_per_block: usize,
    cancel: &AtomicBool,
) -> Result<Vec<Vec<u16>>, Error> {
    let target = blocks
        .checked_mul(symbols_per_block)
        .ok_or_else(|| Error::Invalid("the symbol count overflows".into()))?;
    if target == 0 {
        return Err(Error::Invalid("the chunk decodes to no symbols".into()));
    }
    let count = widths.len();
    if !(1..=16).contains(&count) {
        return Err(Error::Invalid(format!(
            "{count} lanes is not a BCPack lane count"
        )));
    }
    let mut lanes = Vec::new();
    lanes
        .try_reserve_exact(count)
        .map_err(|err| Error::Invalid(format!("cannot hold {count} lanes ({err})")))?;
    for &alphabet_bits in widths {
        if alphabet_bits > 7 {
            return Err(Error::Invalid(format!(
                "lane alphabet bits {alphabet_bits} is outside 0..=7"
            )));
        }
        lanes.push(Lane::new(alphabet_bits, target)?);
    }

    let order: Vec<usize> = (0..count).collect();
    let mut position = 0usize;
    let mut clocks = 0usize;
    let max_clocks = 16usize.saturating_mul(body.len()).saturating_add(4096);
    let mut slots: u32 = 0;
    let mut exhausted: u32 = 0;
    let mut total_symbols = 0usize;
    let mut last_progress: Option<(usize, usize, u32)> = None;
    let mut idle = 0usize;
    let mut decisions = [(false, false, false, 0u8); 16];

    loop {
        clocks += 1;
        if clocks > max_clocks {
            return Err(Error::Invalid(format!(
                "lane decode reached the {max_clocks} clock bound after {position} of {} bytes",
                body.len()
            )));
        }
        if clocks.is_multiple_of(4096) {
            check_cancel(cancel)?;
        }

        // Phase 0: decide grants, then advance, feed and hand off.
        let mut served = 0usize;
        for &index in &order {
            let lane = &lanes[index];
            let bit = 1u32 << index;
            let blocked = lane.sym_full && (slots & bit) != 0;
            let need = lane.need_byte();
            let mut valid = false;
            let mut byte = 0u8;
            if need && !blocked && served < MAX_READS_PER_ROUND && (exhausted & bit) == 0 {
                if position < body.len() {
                    byte = body[position];
                    valid = true;
                    position += 1;
                    served += 1;
                } else {
                    exhausted |= bit;
                }
            }
            decisions[index] = (need, blocked, valid, byte);
        }
        for &index in &order {
            let (need, blocked, valid, byte) = decisions[index];
            let bit = 1u32 << index;
            let lane = &mut lanes[index];
            lane.stall = (need && !valid) || blocked;
            if lane.stall {
                continue;
            }
            if matches!(lane.ctrl, PROCESSING | DRAINING) {
                lane.p0 = if lane.sym_full {
                    forward_state(lane.sym, lane.p1, lane.eab, lane.q)
                } else {
                    lane.p1
                };
            }
            if valid {
                lane.ib = byte;
                lane.ib_full = true;
            }
            if lane.sym_full {
                slots |= bit;
                lane.symbols.push(lane.sym);
                total_symbols += 1;
                lane.sym_full = false;
            }
        }

        // Phase 1: header state machine, renormalisation and decode.
        let mut active: u32 = 0;
        let mut finished = true;
        let mut state_sum = 0u32;
        for (index, lane) in lanes.iter_mut().enumerate() {
            if !lane.stall {
                phase1(index, lane, clocks)?;
            }
            let bit = 1u32 << index;
            if !(lane.done && !lane.sym_full && (slots & bit) == 0) {
                active |= bit;
            }
            finished = finished && lane.done && !lane.sym_full;
            state_sum = state_sum.wrapping_add(u32::from(lane.ctrl));
        }
        if slots != 0 && (slots & active) == active {
            slots = 0;
        }
        if finished {
            for (index, lane) in lanes.iter().enumerate() {
                if !legal_end(lane.final_state) {
                    return Err(Error::Invalid(format!(
                        "lane {index} ended in illegal state {:08x}",
                        lane.final_state
                    )));
                }
                if lane.symbols.len() != target {
                    return Err(Error::Invalid(format!(
                        "lane {index} produced {} symbols, expected {target}",
                        lane.symbols.len()
                    )));
                }
            }
            if position != body.len() {
                return Err(Error::Invalid(format!(
                    "the lanes consumed {position} of {} chunk bytes",
                    body.len()
                )));
            }
            return Ok(lanes.into_iter().map(|lane| lane.symbols).collect());
        }
        let progress = (position, total_symbols, state_sum);
        if Some(progress) != last_progress {
            last_progress = Some(progress);
            idle = 0;
        } else {
            idle += 1;
            if idle > 64 {
                return Err(Error::Invalid(format!(
                    "lane decode stalled after {position} of {} bytes",
                    body.len()
                )));
            }
        }
    }
}

#[cfg(test)]
mod trace_tests {
    use super::{decode_symbol, forward_state};

    #[test]
    fn lane_six_symbol_and_advance_match_the_trace() {
        assert_eq!(decode_symbol(0x0179_84c5, 2, 2), 2);
        assert_eq!(forward_state(2, 0x0179_84c5, 2, 2), 0x0034_4374);
        assert_eq!(decode_symbol(0x3443_7408, 2, 2), 2);
    }
}
