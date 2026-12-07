# lforge-bcpack

Rust decoder for Xbox Series BCPack (MDU rANS) chunks. It reconstructs BC1
(`0x04`), BC3 (`0x0C`), BC4 (`0x10`), BC5 (`0x14`), BC6H (`0x18`) and BC7
(`0x1C`) block bytes in the chunk's stream order; detiling is the caller's
step.

## What is implemented

- The MDU entropy layer: 12 lanes for BC1, BC3, BC4 and BC5, 16 for BC6H and
  BC7, the record/fragment state machine and the byte scheduler.
- BC1 reconstruction, including the 255-entry pre-chunk endpoint window, the
  256-slot preset index history and the 256-entry quadrant codebook.
- BC3 reconstruction: an 8-byte BC4 alpha half and an 8-byte BC1 colour half,
  with the two independent reference chains.
- BC4 reconstruction: two 8-bit endpoints and sixteen 3-bit indices.
- BC5 reconstruction: two BC4 planes.
- BC6H reconstruction for all fourteen modes, including the two-region modes,
  partition anchors, signed index predictors and the unsigned bit layout.
- BC7 reconstruction for all eight modes, including the two-subset and
  three-subset partitions, rotation, index selection, p-bits, the two index
  sets and the 255-entry preset dictionary.
- Decode bounds: the output length must contain whole blocks, every lane must
  produce exactly its symbol count, the chunk must be consumed exactly, every
  lane must end in a legal rANS state, every symbol must fit its lane alphabet,
  and an inconsistent table dependency is an error. Nothing is zero-filled or
  partially returned.

BC2 (`0x08`) was not observed and is not supported.

## Tables and provenance

`src/tables/` contains the fixed format constants, separated by family:
`entropy.rs`, `bc1.rs`, `bcn.rs`, `bc6h.rs` and `bc7.rs`. The values are used
under the project's BCPack constants exception. Attribution and license terms
are in `THIRD_PARTY_NOTICES.md`. Independent derivation and native bit-exact
verification of these values remain open research items.

Checks performed before integration:

- Native framing: 48 bodies across all six families consumed every stored byte,
  produced the declared symbol count and ended in a legal state.
- The complete 705-record native sweep of BC3, BC4, BC5 and BC6H decoded and
  matched the isolated comparison decoder byte for byte in stored order.
- BC1 and BC7 reproduce the comparison decoder on the sampled native bodies and
  the known anchor.

Matching the comparison decoder is a comparison, not an independent SDK oracle.
No game data is committed. Native checks run against the installed game through
`GTA6_ROOT` or the fixture tests and are not part of `cargo test`.

## License

The crate follows the workspace license (GPL-3.0-or-later). The imported
constants retain the notices in `THIRD_PARTY_NOTICES.md`.