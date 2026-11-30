# PMAP metadata decoding

`PMAP` is the third metadata encoding a type 11 row can hold, beside the `LSCH`
family of the same `PSIN` container and the `RBF0` payload. This document
describes how Leonida Forge decodes it, where the code lives, and what the
decoder was validated against. The binary format itself is specified in the
research repository (`formats/metadata/pmap`); this document is about the
implementation.

## Where the code lives

| Layer | Path | Responsibility |
| ----- | ---- | -------------- |
| Framing and grammar | `crates/rage9/src/psin/pmap.rs` | Type table, records, name table, identifier sections, limits, errors, `decode` |
| JSON and XML views | `crates/core/src/pmap.rs` | `document_json`, `document_xml`, `counts` |
| Shared metadata API | `crates/core/src/metadata.rs` | One `Document` over PSIN, PMAP, RBF0 and 0DRP, chosen by signature |
| Identifier inventory | `crates/rage9/src/schema/inventory.rs` | `Inventory::collect_pmap` |
| CLI | `apps/cli/src/inspect.rs`, `apps/cli/src/metadata_names.rs` | `--metadata-output`, `--metadata-xml`, `names metadata inventory` |
| Desktop | `apps/desktop/src/viewers/metadata` | The existing Metadata Viewer (`tree::build_pmap`) |

The framing is the one `crates/rage9/src/psin/mod.rs` already walks; the PMAP
decoder reads the bodies of that walk rather than parsing the container again.
The CLI, the desktop viewer and the identifier inventory drive the same
`lforge_rage9::psin::pmap` decoder; none of them parses PMAP itself.

## The document model

`pmap::decode` returns a `pmap::Document`:

- `mode` and `second` are the two words the `PMAP` directory starts with.
- `types` holds one `TypeEntry` per `PSCH` value, in table order. An entry holds
  the 32-bit type id, the `PSIG` signature stored for it, and a `Definition`: a
  `Structure` (record size, fields, trailer, subtype) or an `Enumeration`
  (member name hashes and their stored values, subtype).
- `blocks` holds one `BlockContent` per directory record: the block number a
  reference stores, its id, offset and length, and what it holds. `Content` is
  `Instances` (records of the structure the block id names), `Names` (the block
  id 1 string table) or `Opaque` (no grammar here, or a block that does not
  divide into records, with the reason).
- `identifiers` holds the `STDN`, `STFN` and `STNS` sections, each with its
  tables of 16-byte identifiers and whether its body tiled exactly. `STNS`
  stores a little-endian table count and version; `STFN` stores one leading word
  that is not the entry count in the one payload carrying the section, so the
  word is kept as stored rather than treated as a count.
- `truncated` and `issues` name what a structural fault cut short and what does
  not add up.

A `Field` is `{reference, name, kind, qualifier, offset}`, exactly as the
`PSCH` schema stores it. `Structure::extent` gives the storage a field covers:
the next stored field's offset, or the record size for the last field. A field
whose name hash is `0x100` is a descriptor: it describes an element type and
occupies no storage.

Nothing is renamed. A type id, a field-name hash and an enumeration member name
stay the 32-bit hashes the document stores; the caller's name table only adds
candidates beside them.

### Values

Only the representations the population establishes are decoded:

| Stored form | `Value` |
| ----------- | ------- |
| `kind` 0, qualifier 0, one byte of 0 or 1 | `Bool` |
| `kind` 0x0B, qualifier 7, four bytes (or eight with a zero tail) | `Hash32` |
| `kind` 0x0B, qualifier 3, sixteen bytes with `0x80 \| len` last | `Text` |
| `kind` 0x0B, qualifier 2, eight bytes, offset in the high bits | `Name` |
| anything else, including any other flag byte | `Opaque { width, bytes }` |
| a field the schema places outside its record | `Partial { width: 0, bytes: [] }` |

`Value::Empty` exists for a document a caller builds; it is not produced here,
because a descriptor is not an instance value. A field placed outside its record
has no storage to read, so a `Partial` value carries no bytes; it is a
structural fault, not an unread value.

A name reference is `(byte offset << 20) | block` and resolves only into the
document's own name table (block 1), and only at an offset that starts an entry.
A null block, a block outside the directory, a block that exists but is not the
name table, an offset that starts no entry and bytes that are not a terminated
string are distinct faults, reported rather than followed. A stored hash is
never replaced by a name. Only the first block with the name-table id is read as
the name table; a repeat keeps its bytes and is reported.

On the validated population the four interpreted forms cover 14,055 of the
47,583 field values; the remaining 33,528 keep their exact bytes. Nothing is
written as a number, a float or a vector that the evidence does not support.

### Decoding status

`Document::status` is one of two:

| Status | Meaning |
| ------ | ------- |
| `decoded` | Every structural check passed: the type table tiled, the block table followed its own chain, every block that names a structure divided into whole records, every identifier body tiled, and no read limit stopped a walk |
| `partial` | A structural fault was recorded: a cut type table, a block table that leaves the 0x10/16-byte chain, a block that is not a whole number of records, a field placed outside its record, an identifier body that does not tile, a checksum mismatch, or a read limit |

A decode that cannot proceed at all is an `Err`, which the shared API reports as
`failed`: the payload is not a `PSIN` container, its framing is broken, the first
section is not `PMAP`, or the type table cannot be read.

An opaque field value does not make a document partial: its extent is
established and its bytes are kept. A block whose id is below `0x100` and names
no type is not a fault either; it is counted by `unread_blocks()` and keeps its
bytes. A block that names a structure but does not divide into its records, a
block whose offset leaves the directory's chain, a span past a body, an unknown
type kind and a read limit do make a document partial.

### Limits

`pmap::Limits` bounds records, instance field values and the fields one type may
declare. The type count, the name-table entry count and the identifier entry
count are the module constants `MAX_TYPES`, `MAX_NODES` and `MAX_IDENTIFIERS`,
which a caller cannot lower. The type count, the member count and the value
budget are checked before allocation, the value budget bounds records times
fields rather than each alone, offsets use checked arithmetic, and a malformed
span stops the walk with a note instead of guessing. The declared member count is
16 bits wide, so the member limit only binds a caller that supplies a lower one.

## Shared metadata API

`lforge_core::metadata::decode_with_split` dispatches to the PMAP decoder when
the payload is a `PSIN` container whose first section is `PMAP`, before the
`LSCH` decoder is tried. `metadata::Document::Pmap` carries the document and
answers the whole surface:

- `format()` returns `pmap`.
- `status()` returns the status above.
- `summary()` returns `{types} types, {instance blocks} instance blocks, {records} records`.
- `schema()` returns `leonida-forge.pmap-document/1`.
- `counts_json()` returns the counts below.
- `document_json(names, sample)` and `document_xml(names, sample, source)` write
  the document under the sample bound.

The schema identifier is the PMAP document's own. A PMAP document is not an
`LSCH` document: its schema is keyed by type id, its instances are records of a
declared size, and its value model is its own, so it does not share
`leonida-forge.psin-document/3`.

The views state the counts they serialize: types, structures, enumerations,
fields, enum members, blocks, instance blocks, stored records, decoded records,
interpreted values, opaque values, partial values, resolved and unresolved name
references, name entries, identifier tables, identifier entries and unread
blocks. `records` is the stored total and `recordsDecoded` the number read, as in
the `LSCH` view. `sample` bounds how many instance blocks are written record by
record; the rest state their record count and the number decoded, so a sampled
view never reads as a complete one. XML marks every instance block with
`written` for the same reason, and JSON marks a written block with
`recordsWritten`. The name table is written whenever `sample`
is non-zero, because no part of it is an instance record. Opaque values are
written with their width and their exact bytes in hex, so a reader can work from
the payload.

## CLI

PMAP uses the metadata workflow the other formats already had; there are no
PMAP-specific commands.

```text
lforge debug archive inspect <archive> --row R --metadata-output doc.json
lforge debug archive inspect <archive> --row R --metadata-output doc.xml --metadata-xml
lforge debug names metadata inventory <archive> --storage --json
```

`--metadata-output` writes `{"schema": ..., "source": ..., "document": ...}`;
with `--metadata-xml` it writes the `<document schema="leonida-forge.pmap-document/1">`
tree instead. The debug structure report names the PMAP document beside the
section walk, so `debug archive inspect` no longer reports the family as framing
only.

`names metadata inventory` collects a PMAP document's type ids, field names and
enumeration member names into the same identifier inventory as the `LSCH` and
`0DRP` documents, and counts its instance blocks in the storage report.

## Desktop

The Metadata Viewer opens a PMAP document through the same
`lforge_core::metadata` API and builds rows with `tree::build_pmap`: a schema
group (structures and enumerations with their fields and members), an instances
group (record blocks with their records and values, the name table with its
strings, opaque blocks), an identifiers group and the issues group. A field row
states the extent the schema implies and the value the decoder established, or
the bytes it kept and the note that the representation is not established. A
resolved name is accented, an unresolved reference and a faulted block are
warnings, and the status line comes from the document.

## What was validated

The population under `D:\GTA VI\data.rpf` holds 56 PMAP payloads, all distinct,
none duplicated by another payload in the walk. They total 1,694,984 logical
bytes, from 216 to 240,940 bytes each. All 56 carry a verified `CHKS` checksum
and row type 11. Section sequences: 52 × `PMAP, PSCH, PSIG, STNS, CHKS`, three
with `STDN` inserted before `STNS`, one with `STFN`.

Every payload decodes, and no document reports an issue:

| Measure | Value |
| ------- | ----- |
| Documents | 56 |
| Decoded / partial / failed | 56 / 0 / 0 |
| Types | 911 |
| Structures / enumerations | 739 / 172 |
| Fields | 3,885 |
| Enumeration members | 850 |
| Instance blocks | 257 |
| Records | 12,289 |
| Interpreted values | 14,055 |
| Opaque values | 33,528 |
| Partial values | 0 |
| Name references resolved / unresolved | 7,115 / 0 |
| Blocks with no decoded grammar | 10 |

Value kinds across the population: 5,164 hashes, 7,115 names, 1,256 flags, 520
inline strings and 33,528 opaque values.

### The wider sample

The research repository records a framing sample of 62 unique PMAP payloads,
which adds six resources outside `data.rpf`. All six were recovered from that
record and decoded one at a time through the archive workflow:

| Resource | Logical size | Sections | Status | Types / blocks / records |
| -------- | -----------: | -------- | ------ | -----------------------: |
| `packs.rpf` row 67 | 248 | `PMAP PSCH PSIG STNS CHKS` | decoded | 1 / 1 / 1 |
| `packs.rpf` row 80 | 462,852 | `PMAP PSCH PSIG STDN STNS CHKS` | decoded | 224 / 178 / 10,806 |
| `packs.rpf` row 145 | 1,292 | `PMAP PSCH PSIG STNS CHKS` | partial | 3 / 2 / 8 |
| `anim.rpf` row 247 | 309,376 | `PMAP PSCH PSIG STDN STNS CHKS` | decoded | 11 / 7 / 7 |
| `anim.rpf` row 248 | 976,116 | `PMAP PSCH PSIG STDN STNS CHKS` | decoded | 17 / 12 / 9,709 |
| `anim.rpf` row 260 | 1,852 | `PMAP PSCH PSIG STNS CHKS` | decoded | 3 / 1 / 1 |

`anim.rpf` row 248 is the largest PMAP payload known and decodes whole: 9,709
records and 38,849 opaque values. `packs.rpf` row 145 is the one document in the
sample that is partial: its block 2 carries id `0x00000100`, which the type table
defines as a 24-byte structure, but the block is 800 bytes and its content is
sparse (sixteen `0x80` bytes then zeros). The decoder keeps the block's bytes,
reports the mismatch and does not invent a record size; whether this block holds
records with a header, another structure, or no records at all is not
established. So 61 of the 62 decode and one is reported as partial.

The same walk through the CLI (`debug names metadata inventory D:\GTA VI\data.rpf
--exe ... --recursive --storage`, 42 archives, 23,075 rows) reports the four
forms separately: 2,517 `LSCH`, 56 `PMAP`, 1,462 `RBF0` and 15,768 `0DRP`, 19,803
recognised resources, 19,800 decoded, three partial and none undecodable. The
three partial documents are `LSCH`, not PMAP: two cut by a value budget (rows 143
and 611) and one whose 55-byte text pool has no terminator (row 338). The PMAP
format contributes 257 record blocks, 10 blocks no grammar reads, no unresolved
reference and no partial document.

Runtime for that walk on the release build is 24.6 seconds wall clock with a peak
working set of 484 MiB; the debug build took 193.6 seconds for the same walk. The
inventory document is 15.7 MB of JSON. A PMAP export, row 42 with 20 types, five
instance blocks and 167 records, is 370 KB as JSON and 143 KB as XML; `LSCH`,
`RBF0` and `0DRP` exports of the same population are 803 KB / 206 KB, 226 KB /
75 KB and 111 KB / 30 KB.

## Unsupported representations

- Composite kinds 0x0C and 0x0D: their framing is not established, so their
  fields stay opaque.
- `PSIG` signatures and the `STDN`, `STFN` and `STNS` bodies: kept as stored.
  The sections parse into tables of 16-byte identifiers, and no meaning is
  claimed for the bytes.
- A block id below `0x100`, other than the name table, is opaque.
- Enum member names and field names are hashes; resolving them needs a name
  table, and a candidate is never written in place of the hash.
