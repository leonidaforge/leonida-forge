# Application capability

What the Leonida Forge application does with each format. This is application
documentation.

What the game's bytes establish is recorded in the research repository. The two
questions are separate: a format can be understood and unimplemented, and a
format can be parsed without its fields being understood. A positive cell here
does not upgrade a research claim, and a gap in research does not by itself
limit the application.

Assessment revision `f398521`, from the recognisers in `crates/core/src/inspect.rs`,
the classifier in `crates/core/src/classify.rs`, the archive commands and the
format documents under `docs/formats/`. No new sample run was made for this
document. Where a cell says validated, the evidence is the command or document
named beside it.

| Format | Recognition | Inspection | Parsing | Decoding | Reconstruction | Export | Rendering | Writing |
| ------ | ----------- | ---------- | ------- | -------- | -------------- | ------ | --------- | ------- |
| RPF9 | Implemented and validated: magic and header; 22 archives authenticated | Implemented and validated | Implemented and validated: columnar table of contents after metadata authentication | Implemented and validated: chunked encodings 2, 3 and 4. Every encoding-4 entry and every transformed entry decoded through `archive verify` | Not applicable | Implemented and validated: `extract`, `manifest` and `ls`; `search` and `recover` implemented, not validated here | Not applicable | Unsupported |
| RDS5 | Implemented: `RDS5` signature and `ETPF` extent | Implemented | Implemented: header, record array, entry table with field ranges and block catalogue | Implemented: storage classes `0x00` and `0x20`; texture viewer decodes formats 28, 71/72, 77, 80, 83, 98 and 99, with format 54 as a candidate reading. Class `0x04` and other classes are reported, not decoded | Not applicable | Not applicable | Implemented: single-image and dictionary texture viewers | Unsupported |
| RBF0 | Implemented: `RBF0` signature | Implemented: header, object tree, name dictionary, field names, attributes and text nodes | Implemented: token stream and document model | Implemented: 238 of 238 unique payloads parsed | Not applicable | Implemented: `archive inspect --metadata-output` writes JSON or XML | Not applicable | Unsupported |
| PSIN | Implemented: `PSIN` magic, `LSCH` and `PMAP` families | Implemented: family, schema, blocks and records | Implemented: section walk, block table, structure and field tables, enums, references, arrays and maps | Implemented: `LSCH` and `PMAP` decode; names stay hashes; blocks with no defined structure are reported | Not applicable | Implemented: `archive inspect --metadata-output` writes JSON or XML | Not applicable | Unsupported |
| 0DRP metadata resource | Implemented: `meta-resource` tag and header shape | Implemented: header, schema, blocks, roots and issues | Implemented: table walk, block table, records, pools, arrays, maps and text references | Implemented: 15,767 of 15,768 resources of `data.rpf` decode completely; four blocks of one resource are reported undecoded | Not applicable | Implemented: `archive inspect --metadata-output` writes JSON or XML | Not applicable | Unsupported |
| Resource page serialization | Implemented | Implemented: page listing | Implemented: page map and stream containers | Implemented: zlib streams inflate to their recorded size | Partial: page-level output only, no object graph | Implemented: `archive resource` | Not applicable | Unsupported |
| EDUP, KB2j/KB2n, GFX\*, ADAT | Implemented: signatures recognised by `binary inspect` and `archive inspect` | Implemented: header and framing walked; GFx tag bodies stay opaque | Implemented: EDUP entry framing, KB2 frame index, GFx tag walk, ADAT stream and packet tables | Not implemented: no semantic decode and no payload meaning | Not applicable | Not applicable | Unsupported | Unsupported |
| SGD5, type 14, PTFX | Unsupported: unrecognised by `binary inspect` and `archive inspect` | Unsupported | Unsupported | Unsupported | Not applicable | Unsupported | Unsupported | Unsupported |

## Distinctions this table relies on

- A structural parse is not a semantic decode. PSIN gives no tag or field a
  meaning, EDUP compares no key unless a store set is supplied, ADAT names no
  codec, and KB2 decodes no frame.
- Recognition is not support. SGD5 and type 14 have research documents but no
  application recogniser.
- A research tool is not an application feature. The inspectors under
  `research/tools` are independent of the application's inspectors.
- A successful render is not a proof that the format is understood. The texture
  viewer can decode a sampled level without the allocation being rebuilt.

When a capability changes, update this table and the command or document that
demonstrates it. Format facts stay in the research repository.
