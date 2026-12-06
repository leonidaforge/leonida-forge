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
