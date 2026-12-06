//! BC1 reconstruction: twelve lane symbols to one BC1 block per record.
//!
//! Lane 1 is the index reference `x`; lane 0 adds a folded endpoint distance,
//! so the endpoint reference is `(x + unzigzag(lane 0)) & 0xff`. A reference
//! before block 0 reads the 255-entry preset window at `(block - distance) &
//! 0xff`. The four index lanes map through the 256-entry codebook; their four
//! selectors are added modulo 4 to the pixels of block `block - x`, or to the
//! preset index history when `x` reaches before block 0.

use std::sync::atomic::AtomicBool;

use crate::tables::{BC1_INDEX_HISTORY, BC1_QUADS, BC1_WINDOW, BC1_WINDOW_KNOWN};
use crate::{Error, check_cancel, residual};

const ENDPOINT_WIDTHS: [u8; 6] = [5, 6, 5, 5, 6, 5];
const QUAD_ORIGIN: [(usize, usize); 4] = [(0, 0), (2, 0), (0, 2), (2, 2)];
const GROUP_PIXEL: [(usize, usize); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];

/// Assemble `blocks` BC1 blocks, in stream order, from the twelve lane
/// symbol streams.
pub(crate) fn assemble(
    lanes: &[Vec<u16>],
    blocks: usize,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, Error> {
    if lanes.len() != 12 {
        return Err(Error::Invalid(format!(
            "BC1 needs 12 lanes, got {}",
            lanes.len()
        )));
    }
    for (index, lane) in lanes.iter().enumerate() {
        if lane.len() != blocks {
            return Err(Error::Invalid(format!(
                "BC1 lane {index} has {} symbols, expected {blocks}",
                lane.len()
            )));
        }
    }
    let mut out = Vec::new();
    out.try_reserve_exact(blocks * 8)
        .map_err(|err| Error::Invalid(format!("cannot hold {blocks} BC1 blocks ({err})")))?;
    let mut fields = vec![[0u8; 6]; blocks];
    let mut selectors = vec![0u32; blocks];

    for i in 0..blocks {
        if i % 4096 == 0 {
            check_cancel(cancel)?;
        }
        let x = (lanes[1][i] & 0xFF) as u32;
        let distance = x.wrapping_add(crate::unzigzag(lanes[0][i]) as u32) & 0xFF;
        let base: [u8; 6] = if distance == 0 {
            [0; 6]
        } else if distance as usize <= i {
            fields[i - distance as usize]
        } else {
            let slot = (i.wrapping_sub(distance as usize)) & 0xFF;
            if slot == 0 || !BC1_WINDOW_KNOWN[slot] {
                return Err(Error::Invalid(format!(
                    "block {i} needs endpoint window slot {slot}, which is not established"
                )));
            }
            BC1_WINDOW[slot]
        };
        let mut values = [0u8; 6];
        for c in 0..6 {
            let modulus = 1u32 << ENDPOINT_WIDTHS[c];
            values[c] = ((u32::from(base[c])
                + u32::from(residual(lanes[2 + c][i], ENDPOINT_WIDTHS[c])))
                & (modulus - 1)) as u8;
        }
        fields[i] = values;

        let mut residual_pixels = [0u8; 16];
        for (q, &(ox, oy)) in QUAD_ORIGIN.iter().enumerate() {
            let code = BC1_QUADS[(lanes[8 + q][i] & 0xFF) as usize];
            for (k, &(dx, dy)) in GROUP_PIXEL.iter().enumerate() {
                residual_pixels[(oy + dy) * 4 + ox + dx] = (code >> (2 * k)) & 3;
            }
        }
        let base_pixels: u32 = if x == 0 {
            0
        } else if x as usize <= i {
            selectors[i - x as usize]
        } else {
            let slot = (i.wrapping_sub(x as usize)) & 0xFF;
            BC1_INDEX_HISTORY[slot]
        };
        let mut word = 0u32;
        for (pixel, &residual) in residual_pixels.iter().enumerate() {
            let base_selector = ((base_pixels >> (2 * pixel)) & 3) as u8;
            word |= u32::from((base_selector + residual) & 3) << (2 * pixel);
        }
        selectors[i] = word;
        let c0 = (u16::from(values[0]) << 11) | (u16::from(values[1]) << 5) | u16::from(values[2]);
        let c1 = (u16::from(values[3]) << 11) | (u16::from(values[4]) << 5) | u16::from(values[5]);
        out.extend_from_slice(&c0.to_le_bytes());
        out.extend_from_slice(&c1.to_le_bytes());
        out.extend_from_slice(&word.to_le_bytes());
    }
    Ok(out)
}
