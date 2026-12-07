use std::sync::atomic::AtomicBool;

use crate::tables::{
    BC1_INDEX_HISTORY, BC1_QUADS, BC1_WINDOW, BC1_WINDOW_KNOWN, BC7_CONTROLS, BC7_DICTIONARY,
};
use crate::{residual, unzigzag};

#[test]
fn zigzag_residuals_follow_the_format() {
    assert_eq!(unzigzag(0), 0);
    assert_eq!(unzigzag(1), -1);
    assert_eq!(unzigzag(2), 1);
    assert_eq!(unzigzag(3), -2);
    assert_eq!(residual(1, 5), 31);
    assert_eq!(residual(2, 5), 1);
}

#[test]
fn every_bc1_window_slot_except_zero_is_established() {
    assert_eq!(BC1_WINDOW_KNOWN.iter().filter(|&&known| known).count(), 255);
    assert!(!BC1_WINDOW_KNOWN[0]);
    assert!(BC1_WINDOW_KNOWN[1] && BC1_WINDOW_KNOWN[255]);
    assert_eq!(BC1_WINDOW[0], [0; 6]);
}

#[test]
fn the_bc1_codebook_is_a_bijection() {
    let mut seen = [false; 256];
    for &code in BC1_QUADS.iter() {
        assert!(!seen[code as usize], "duplicate code {code:#04x}");
        seen[code as usize] = true;
    }
    assert!(seen.iter().all(|&value| value));
}

#[test]
fn the_bc7_tables_are_complete() {
    assert_eq!(BC7_CONTROLS.len(), 285);
    assert!(
        BC7_CONTROLS
            .iter()
            .all(|value| value[0] < 8 && value[3] <= 1)
    );
    assert_eq!(BC7_DICTIONARY.len(), 255);
    assert_eq!(BC7_DICTIONARY[0].ep.len(), 24);
    assert_eq!(BC7_DICTIONARY[0].ix.len(), 32);
}

#[test]
fn a_zero_bc1_record_is_the_zero_block() {
    let lanes = vec![vec![0u16; 1]; 12];
    let cancel = AtomicBool::new(false);
    let out = crate::bc1::assemble(&lanes, 1, &cancel).expect("zero record");
    assert_eq!(out, [0, 0, 0, 0, 0xAA, 0xAA, 0xAA, 0xAA]);
}

#[test]
fn a_pre_chunk_bc1_reference_reads_the_ring_slot() {
    // Unzigzag(1) = -1, so a lone block at index 0 with x = 0 reads slot
    // (0 - 255) & 0xff = 1. The preset there is [7, 29, 6, 8, 30, 7].
    let mut lanes = vec![vec![0u16; 1]; 12];
    lanes[0][0] = 1;
    let cancel = AtomicBool::new(false);
    let out = crate::bc1::assemble(&lanes, 1, &cancel).expect("window record");
    let c0 = u16::from(BC1_WINDOW[1][0]) << 11
        | u16::from(BC1_WINDOW[1][1]) << 5
        | u16::from(BC1_WINDOW[1][2]);
    let c1 = u16::from(BC1_WINDOW[1][3]) << 11
        | u16::from(BC1_WINDOW[1][4]) << 5
        | u16::from(BC1_WINDOW[1][5]);
    assert_eq!(&out[..2], &c0.to_le_bytes());
    assert_eq!(&out[2..4], &c1.to_le_bytes());
}

#[test]
fn a_block_index_reference_adds_to_the_previous_selectors() {
    let mut lanes = vec![vec![0u16; 2]; 12];
    lanes[1][1] = 1;
    let cancel = AtomicBool::new(false);
    let out = crate::bc1::assemble(&lanes, 2, &cancel).expect("index chain");
    assert_eq!(&out[4..8], &0xAAAA_AAAAu32.to_le_bytes());
    // Every residual selector is 2 and every base selector is 2, so the sum
    // wraps to 0.
    assert_eq!(&out[12..16], &0u32.to_le_bytes());
}

#[test]
fn a_pre_chunk_index_reference_reads_the_preset_slot() {
    let mut lanes = vec![vec![0u16; 1]; 12];
    lanes[1][0] = 1;
    let cancel = AtomicBool::new(false);
    let out = crate::bc1::assemble(&lanes, 1, &cancel).expect("index preset");
    let mut expected = 0u32;
    for pixel in 0..16 {
        let base = (BC1_INDEX_HISTORY[255] >> (2 * pixel)) & 3;
        expected |= ((base + 2) & 3) << (2 * pixel);
    }
    assert_eq!(&out[4..8], &expected.to_le_bytes());
}

#[test]
fn an_endpoint_block_reference_reuses_the_previous_fields() {
    let mut lanes = vec![vec![0u16; 2]; 12];
    lanes[2][0] = 1; // R0 residual -1, stored as 31
    lanes[0][1] = 2; // unzigzag = 1, so the endpoint reference is block 0
    let cancel = AtomicBool::new(false);
    let out = crate::bc1::assemble(&lanes, 2, &cancel).expect("endpoint chain");
    let c0 = u16::from_le_bytes([out[8], out[9]]);
    assert_eq!(c0 >> 11, 31);
}

#[test]
fn a_length_without_whole_blocks_is_refused() {
    let cancel = AtomicBool::new(false);
    let error = crate::decode(crate::Codec::Bc1, &[0], 7, &cancel).unwrap_err();
    assert!(error.to_string().contains("whole"));
}

use crate::bcn::{ALPHA_CODE, COLOUR_CODE, Family};
use crate::tables::{
    BC3_DICTIONARY, BC3_PAIRS, BC3_QUADS, BC4_DICTIONARY, BC4_PAIRS, BC5_DICTIONARY, BC5_PAIRS,
    BC6H_ENDPOINTS, BC6H_INDICES, BC6H_OPS, BC6H_PARTITIONS,
};

fn alpha_half(pair: [u8; 2]) -> [u8; 8] {
    let mut value = 0x8080u64;
    for pixel in 0..16 {
        let position = pair[pixel % 2];
        value |= u64::from(ALPHA_CODE[usize::from(position)]) << (16 + 3 * pixel);
    }
    value.to_le_bytes()
}

#[test]
fn the_new_family_tables_have_the_expected_shape() {
    assert_eq!(BC3_PAIRS.len(), 64);
    assert_eq!(BC4_PAIRS.len(), 64);
    assert_eq!(BC5_PAIRS.len(), 64);
    assert_eq!(BC3_QUADS.len(), 256);
    assert_eq!(BC3_DICTIONARY.len(), 255);
    assert_eq!(BC4_DICTIONARY.len(), 255);
    assert_eq!(BC5_DICTIONARY.len(), 255);
    assert_eq!(BC6H_ENDPOINTS.len(), 256);
    assert_eq!(BC6H_INDICES.len(), 256);
    assert_eq!(BC6H_PARTITIONS.len(), 32);
    assert_eq!(BC6H_OPS.len(), 14);
    for entry in BC3_DICTIONARY.iter() {
        assert!(entry.ep[2] < 32 && entry.ep[3] < 64 && entry.ep[4] < 32);
        assert!(entry.ep[5] < 32 && entry.ep[6] < 64 && entry.ep[7] < 32);
        assert!(entry.ix.iter().all(|&value| value < 8));
    }
}

#[test]
fn a_zero_bc4_record_is_the_zero_alpha_half() {
    let lanes = vec![vec![0u16; 1]; 12];
    let cancel = AtomicBool::new(false);
    let out = crate::bcn::assemble(Family::Bc4, &lanes, 1, &cancel).expect("zero record");
    assert_eq!(out, alpha_half(BC4_PAIRS[0]));
}

#[test]
fn a_zero_bc5_record_is_two_zero_alpha_halves() {
    let lanes = vec![vec![0u16; 2]; 12];
    let cancel = AtomicBool::new(false);
    let out = crate::bcn::assemble(Family::Bc5, &lanes, 1, &cancel).expect("zero record");
    let half = alpha_half(BC5_PAIRS[0]);
    assert_eq!(&out[..8], &half);
    assert_eq!(&out[8..], &half);
}

#[test]
fn a_zero_bc3_record_is_zero_alpha_and_colour() {
    let lanes = vec![vec![0u16; 2]; 12];
    let cancel = AtomicBool::new(false);
    let out = crate::bcn::assemble(Family::Bc3, &lanes, 1, &cancel).expect("zero record");
    assert_eq!(&out[..8], &alpha_half(BC3_PAIRS[0]));
    let mut word = 0u32;
    let quad = BC3_QUADS[0];
    for (q, code) in quad.into_iter().enumerate() {
        let (ox, oy) = ((q & 1) * 2, (q >> 1) * 2);
        for (k, (dx, dy)) in [(0, 0), (1, 0), (0, 1), (1, 1)].into_iter().enumerate() {
            word |= u32::from(COLOUR_CODE[usize::from(code)]) << (2 * (4 * (oy + dy) + ox + dx));
            let _ = k;
        }
    }
    assert_eq!(&out[8..12], &[0, 0, 0, 0]);
    assert_eq!(&out[12..16], &word.to_le_bytes());
}

#[test]
fn a_bc4_block_reference_reproduces_the_previous_block() {
    let mut lanes = vec![vec![0u16; 2]; 12];
    let zero = BC4_PAIRS
        .iter()
        .position(|pair| *pair == [0, 0])
        .expect("zero pair");
    for lane in lanes.iter_mut().take(12).skip(4) {
        lane[1] = zero as u16;
    }
    lanes[1][1] = 1;
    let cancel = AtomicBool::new(false);
    let out = crate::bcn::assemble(Family::Bc4, &lanes, 2, &cancel).expect("block reference");
    assert_eq!(&out[..8], &out[8..16]);
}

#[test]
fn a_bc4_preset_reference_reads_the_dictionary() {
    let mut lanes = vec![vec![0u16; 1]; 12];
    lanes[0][0] = 1; // unzigzag = -1: endpoint reference 255, slot 254
    let cancel = AtomicBool::new(false);
    let out = crate::bcn::assemble(Family::Bc4, &lanes, 1, &cancel).expect("preset reference");
    let entry = BC4_DICTIONARY[254];
    let mut expected = u64::from(entry.ep[0] ^ 0x80) | u64::from(entry.ep[1] ^ 0x80) << 8;
    for pixel in 0..16 {
        let position = BC4_PAIRS[0][pixel % 2];
        expected |= u64::from(ALPHA_CODE[usize::from(position)]) << (16 + 3 * pixel);
    }
    assert_eq!(out, expected.to_le_bytes());
}

#[test]
fn a_bc6h_zero_control_packs_a_block() {
    let lanes = vec![vec![0u16; 2]; 16];
    let cancel = AtomicBool::new(false);
    let out = crate::bc6h::assemble(&lanes, 1, &cancel).expect("zero control");
    assert_eq!(out.len(), 16);
    // Mode 0 has a two-bit prefix of zero.
    assert_eq!(out[0] & 3, 0);
}

#[test]
fn a_bc6h_undefined_control_is_refused() {
    let mut lanes = vec![vec![0u16; 2]; 16];
    lanes[15][0] = 14;
    let cancel = AtomicBool::new(false);
    let error = crate::bc6h::assemble(&lanes, 1, &cancel).unwrap_err();
    assert!(error.to_string().contains("control"), "{error}");
    lanes[15][0] = 10;
    lanes[15][1] = 1;
    let error = crate::bc6h::assemble(&lanes, 1, &cancel).unwrap_err();
    assert!(error.to_string().contains("control"), "{error}");
}

#[test]
fn wrong_lane_counts_and_symbol_counts_are_refused() {
    let cancel = AtomicBool::new(false);
    let error =
        crate::bcn::assemble(Family::Bc4, &vec![vec![0u16; 1]; 11], 1, &cancel).unwrap_err();
    assert!(error.to_string().contains("12 lanes"), "{error}");
    let error =
        crate::bcn::assemble(Family::Bc4, &vec![vec![0u16; 2]; 12], 1, &cancel).unwrap_err();
    assert!(error.to_string().contains("expected 1"), "{error}");
    let error = crate::bc6h::assemble(&vec![vec![0u16; 2]; 15], 1, &cancel).unwrap_err();
    assert!(error.to_string().contains("16 lanes"), "{error}");
    let error = crate::bc6h::assemble(&vec![vec![0u16; 1]; 16], 1, &cancel).unwrap_err();
    assert!(error.to_string().contains("expected 2"), "{error}");
}

#[test]
fn new_family_lengths_and_empty_chunks_are_refused() {
    let cancel = AtomicBool::new(false);
    let error = crate::decode(crate::Codec::Bc3, &[0], 15, &cancel).unwrap_err();
    assert!(error.to_string().contains("whole"), "{error}");
    let error = crate::decode(crate::Codec::Bc4, &[], 8, &cancel).unwrap_err();
    assert!(error.to_string().contains("empty"), "{error}");
    let error = crate::decode(crate::Codec::Bc6h, &[0], 15, &cancel).unwrap_err();
    assert!(error.to_string().contains("whole"), "{error}");
}

#[test]
fn bc7_controls_cover_all_eight_modes() {
    let mut seen = [false; 8];
    for control in BC7_CONTROLS.iter() {
        seen[usize::from(control[0])] = true;
    }
    assert!(seen.iter().all(|&value| value));
}

#[test]
fn a_truncated_new_family_chunk_is_refused() {
    let cancel = AtomicBool::new(false);
    for codec in [
        crate::Codec::Bc3,
        crate::Codec::Bc4,
        crate::Codec::Bc5,
        crate::Codec::Bc6h,
    ] {
        let error = crate::decode(codec, &[0x00], 16, &cancel).unwrap_err();
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn an_impossible_output_length_is_refused() {
    let cancel = AtomicBool::new(false);
    let length = usize::MAX & !15;
    let error = crate::decode(crate::Codec::Bc6h, &[0], length, &cancel).unwrap_err();
    assert!(!error.to_string().is_empty());
}
