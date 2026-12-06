# Application capability

What the Leonida Forge application does with each format. This is application
documentation.

What the game's bytes establish is recorded in the research repository. The two
questions are separate: a format can be understood and unimplemented, and a
format can be parsed without its fields being understood. A positive cell here
does not upgrade a research claim, and a gap in research does not by itself
limit the application.

Assessed from the recognisers in `crates/core/src/inspect.rs`, the classifier in
`crates/core/src/classify.rs`, the archive commands and the format documents under
`docs/formats/`. A cell says validated only where it names the run or the document
that shows it.

| Format | Format reference | Recognition | Inspection | Parsing | Decoding | Reconstruction | Export | Rendering | Writing |
| ------ | ---------------- | ----------- | ---------- | ------- | -------- | -------------- | ------ | --------- | ------- |
| RPF9 | `research/formats/containers/rpf9` | Implemented and validated | Implemented and validated | Implemented and validated: native table of contents after authentication | Implemented and validated: chunked encodings 2, 3 and 4, including every transformed entry | Not applicable | Implemented and validated: `extract`, `manifest` and `ls`; `search` and `recover` implemented, not validated here | Not applicable | Unsupported |
| RDS5 | `research/formats/containers/rds5` | Implemented | Implemented | Implemented | Implemented: storage classes `0x00` and `0x20`; texture formats 28, 65, 71/72, 77, 80, 83, 98 and 99, with format 54 as a candidate. Classes `0x04`, `0x0C`, `0x10`, `0x14`, `0x18` and `0x1C` are reported, not decoded | Not applicable | Not applicable | Implemented: single-image and dictionary texture viewers | Unsupported |
| RBF0 | `research/formats/metadata/rbf0` | Implemented | Implemented | Implemented | Implemented: every reachable payload of the population parsed | Not applicable | Implemented: `archive inspect --metadata-output` writes JSON or XML | Not applicable | Unsupported |
| PSIN | `research/formats/metadata/psin`, `research/formats/metadata/pmap` | Implemented | Implemented | Implemented | Implemented: `LSCH` and `PMAP`; names stay hashes; blocks with no defined structure are reported | Not applicable | Implemented: `archive inspect --metadata-output` writes JSON or XML | Not applicable | Unsupported |
| 0DRP metadata resource | `research/formats/metadata/odrp` | Implemented | Implemented | Implemented | Implemented: 15,767 of 15,768 resources of `data.rpf` decode completely; four blocks of one resource are reported undecoded | Not applicable | Implemented: `archive inspect --metadata-output` writes JSON or XML | Not applicable | Unsupported |
| Resource page serialization | `research/formats/resources` | Implemented | Implemented | Implemented | Implemented | Partial: page-level output only, no object graph | Implemented: `archive resource` | Not applicable | Unsupported |
| ADAT | `research/formats/unknown` | Implemented | Implemented | Implemented | Implemented: `0x0B` streams decode as Opus; codec byte `0x02` and unclassified bytes are reported, not decoded | Not applicable | Not applicable | Implemented: audio player with stream selection, transport, seek timeline, volume and WAV export; a stream whose rate differs from the device's is resampled | Unsupported |
| EDUP, KB2j/KB2n, GFX\* | `research/formats/unknown` | Implemented | Implemented | Implemented | Not implemented: no semantic decode; no Bink 2 video decoder is available in this build | Not applicable | Not applicable | Implemented: media information view that reports the parsed structure and states that video playback is unsupported | Unsupported |
| SGD5, type 14, PTFX | `research/formats/unknown` | Unsupported | Unsupported | Unsupported | Unsupported | Not applicable | Unsupported | Unsupported | Unsupported |

## Distinctions this table relies on

- A structural parse is not a semantic decode. PSIN gives no tag or field a
  meaning, EDUP compares no key unless a store set is supplied, the ADAT
  container names no codec, and KB2 decodes no frame.
- An audio or video capability is stated only for what plays. ADAT `0x0B`
  streams play as Opus because the packets decode as Opus under two independent
  decoders and the decoder's frame count matches the packet headers; no codec
  field states it. KB2 stays information only.
- Recognition is not support. SGD5 and type 14 have research documents but no
  application recogniser.
- A research tool is not an application feature. The inspectors under
  `research/tools` are independent of the application's inspectors.
- A successful render is not a proof that the format is understood. The texture
  viewer can decode a sampled level without the allocation being rebuilt.

When a capability changes, update this table and the command or document that
demonstrates it. Format facts stay in the research repository.

