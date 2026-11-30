# Metadata field representations

A `PSIN` container and a `0DRP` resource store fields, arrays and maps. This
document is how Leonida Forge reads a field value: which type words have an
established width, which are interpreted, which are kept as opaque bytes, and
which containers the decoder links rather than copies. The format facts are in
the research repository (`formats/metadata/psin/README.md`,
`formats/metadata/odrp/README.md`); this file is the implementation.

## The value model

`Value` distinguishes five outcomes, and the counts keep them apart:

| Kind | Meaning |
| ---- | ------- |
| `scalar`, `enum`, `bitset`, `structure`, `reference`, `array`, `map`, `text`, `text_slot` | the value is read |
| `opaque` | the stored width is established and the meaning is not; the bytes are kept whole |
| `unresolved` | the width is not established, or the storage is narrower than the type |

An opaque value carries `width` and `widthEvidence`. It is never counted as an
interpreted value. A field whose type states no width at all stays `unresolved`
with a reason (`no_established_width`, `storage_narrower_than_type`,
`field_past_record`, `inline_array_not_decoded`).

## Widths established by the population

Every width below was measured over every metadata document of `data.rpf` on
2026-11-29, not over one field. The width is the extent the great majority of
fields of that type occupy, and in every field whose extent is wider the bytes past
the width are zero, so the wider slot is the value plus padding.

| Type word | Width | What it is |
| --------- | ----: | ---------- |
| `0x14` | 4 | not interpreted; every wider slot is zero past four bytes |
| `0x0c` | 4 | not interpreted; every wider slot is zero past four |
| `0x17` | 8 | not interpreted |
| `0x30` | 8 | not interpreted; two single-precision floats is a candidate, not a claim |
| `0x31` | 16 | not interpreted; four single-precision floats is a candidate, not a claim |
| `0x35` | 48 | not interpreted |
| `0x36` | 64 | not interpreted |
| `0x4b` | 4 | not interpreted |
| `0x0d` | 16 | not interpreted |
| `0x40` | 16 | not interpreted |
| `0x5a` and every qualifier of it | 8 | not interpreted |
| `0x76` | 16 | not interpreted |
| `0x0e4d`, `0x044d`, `0x084d`, `0x124d`, `0x1d4d`, `0x1e4d`, `0x0f4d` | 4 | not interpreted; every composite code whose low byte is `0x4d` |
| `0x014f`, `0x024f`, `0x034f`, `0x054f`, `0x064f`, `0x074f`, `0x0f4f` | 8 | not interpreted; every composite code whose low byte is `0x4f` |

The composite rule is a rule about the observed pairs, not an established
encoding: what the high byte selects is unknown. No observed occurrence
contradicts it. A composite code outside the two families stays `unresolved`.

`0x77` is left unresolved. 715 of its 720 fields have zero bytes past eight, so
an eight-byte value in a sixteen-byte slot and a sixteen-byte value cannot be
told apart.

## Bit sets

The qualifier is the declared bit count. The code fixes the lane:

| Code | Lane |
| ---- | ---: |
| `0x63` | 1 byte |
| `0x64` | 2 bytes |
| `0x65` | 4 bytes |
| `0x68` | 8 bytes |

The stored width is the bit count rounded up to whole lanes. The auxiliary word
names the enumeration the bits belong to. `Value::Bitset` keeps `bytes`, `width`,
`lane`, `bit_count` and `enumeration`. Nothing is cut: a 205-bit set keeps its
28 bytes. The population contains 79,291 PSIN bit sets wider than one 64-bit
word, which the previous representation would have truncated to eight bytes.
A qualifier of zero declares no count, so the field is `unresolved`.

## Enumerations

`0x60`, `0x61` and `0x62` are 1, 2 and 4-byte enumeration values; the auxiliary
word names the table and each value is matched against its members. Signedness is
not established, so a member stored as a sign-extended 32-bit value matches too.

## Containers

| Code | Header | Elements |
| ---- | ------ | -------- |
| `0x52` | `{u64 reference, u16 length, u16 capacity, u32 zero}` | at the target block's stride |
| `0x5c` | `{u32 length, u32 capacity, u64 reference}` | at the target block's stride |
| `0x71` | `{u64 one, u64 reference, u16 length, u16 capacity, u32 zero}` | entry records the reference names |
| `0x73` | `{u32 capacity, u32 length, u64 reference}` | entry records the reference names |
| `0x75` | `{u32 length, u32 bucket count, u64 reference}` | entry records the reference names |

`0x73` is the one map whose capacity comes before its entry count: 32 slots and
1 to 6 used entries in every observed map, and the entry block advances by the
capacity times the entry stride. The key and value descriptors are the low and
high halves of the auxiliary word, as for `0x71`.

`0x50`, `0x53` and `0x54` are inline arrays. The qualifier is the index of the
element descriptor in the owning structure, the auxiliary word is the element
count, and the elements are stored in the record at the field's offset. The
element width is the descriptor's own width; when the descriptor has an
established opaque width, the elements are kept at that width. The array fits
when `count × stride` is no larger than the field's extent; the rest of the
extent is padding, not more elements.

## Map entries

A map's entries are links into the block its reference names, not copies. A link
states `block`, `record`, `offset`, `structure` and `decoded`. `decoded` is false
when the target block was not read or the record lies past the decoded prefix, so
a structurally valid link never implies a decoded record. `available` and
`unavailable` count the links. `data.rpf` has 1,040 unavailable entries, all in
documents whose entry blocks were cut by the node budget or left unsupported.

## Text pools

A `0x10` block is NUL-terminated strings. The block must end with a NUL; a block
that does not is reported as `text_not_terminated` rather than split on a guess.
Each part is decoded as UTF-8 when it is valid and kept as bytes when it is not.
This replaced an ASCII-only rule that refused 30 pools of valid UTF-8 text with
`\r\n` line endings.

## Schema

`leonida-forge.psin-document/3` and `leonida-forge.odrp-document/3` state the
representation they serialize: `opaque` values with `width` and
`widthEvidence`, bit sets as `bytes` with `width` and `lane`, and map links with
`decoded`, `available` and `unavailable`. Version 2 used the same identifier for
two different map representations, which is the compatibility defect version 3
corrects. `leonida-forge.rbf0-document/1` is unchanged.

## Counts

| Field | Meaning |
| ----- | ------- |
| `opaqueFields` | values whose stored width is established and whose meaning is not |
| `bitsetsWide` | bit sets wider than one 64-bit word, kept whole |
| `mapEntriesUnavailable` | map entries whose target record was not decoded |
| `unknownFieldTypes[]` | unresolved values by complete type word, with extents, padding evidence, auxiliary words, owning structures, samples and resources |
| `opaqueFieldTypes[]` | opaque values by complete type word, with their width and evidence |
| `fieldKinds[]` | every stored field value by complete type word and representation |
| `containerFaultExamples` | one example resource per container fault category |

## Limits

`data.rpf`, recursive, 23,075 rows, 19,744 documents decoded, 3 partial, 0
failed. PSIN has 5,057 unresolved field values across 2 type words (`0x42`,
4,337 and `0x77`, 720), 1,205,785 opaque values across 65 words, 79,291 bit sets
wider than one 64-bit word, 1,040 map entries whose record was not decoded,
141,507 kept array elements, 45 pools kept as bytes, 26 failed containers (23
whose element type establishes no width in rows 312 and 667, and 3 in row 167:
two lengths beyond the capacity and one offset past its block), 6 references
that bind nowhere, 4 truncated pools, 2 truncated documents and 1 unsupported
block. `0DRP` has 0 unresolved values, 264,051 opaque values across 8 words, 725
kept array elements and 3 pools kept as bytes.
