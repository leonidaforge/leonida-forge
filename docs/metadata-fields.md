# Metadata field representations

A `PSIN` container and a `0DRP` resource store fields, arrays and maps. This
document is how Leonida Forge reads a field value: which type words have an
established width, which are interpreted, which are kept as opaque bytes, and
which containers the decoder links rather than copies. The format facts are in
the research repository (`formats/metadata/psin/README.md`,
`formats/metadata/odrp/README.md`); this file is the implementation.

## The type word, at three levels

A field's type word is one 32-bit word and it is read at three levels, which are
not interchangeable:

| Level | Bits | What it selects |
| ----- | ---- | --------------- |
| The word | 0 to 31 | the code and its qualifier |
| The code | 0 to 15 | the storage family, or the interpreted type; for a composite code its low byte names the family and its high byte was one of `0x01`, `0x02`, `0x03`, `0x04`, `0x05`, `0x06`, `0x07`, `0x08`, `0x0e`, `0x0f`, `0x12`, `0x1d` or `0x1e` |
| The qualifier | 16 to 31 | the bit count of a bit set, the element descriptor index of an inline array, the width of an identifier, or nothing |

The low byte of a composite code names the family whose width applies, and the
byte above it is not established as anything. The rule therefore covers the pairs
that were observed: a composite code of one of those byte pairs is read at the
family's width, and a combination that was never observed stays `unresolved`
rather than borrowing a width.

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

Every width below was measured over every `PSIN`/`LSCH` and `0DRP` document of
`data.rpf` on 2026-11-30, not over one field. The type words are `LSCH`
vocabulary; `PMAP` stores its own kind and qualifier bytes, so its values are not
part of this table. Each type word's fields were counted by the extent the schema
gives them: none is narrower than the width, and every field whose extent is
wider has an all-zero tail, so the wider slot is the value plus padding. `0x31`
never has a wider slot, so its width rests on the fields agreeing.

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
A qualifier of zero declares no count, so the field is `unresolved`; an array
whose element descriptor is such a field is therefore unread rather than read at
an invented stride.

The serialized value names the legacy word `bitsLow64` and says in a `note` that
the whole value is `bytes`; a reader must not treat the low 64 bits as the set.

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
| `0x73` | `{u32 first word, u32 length, u64 reference}` | entry records the reference names |
| `0x75` | `{u32 length, u32 second word, u64 reference}` | entry records the reference names |

For `0x52`, `0x5c` and `0x71` the second length word is a capacity, and a length
beyond it contradicts the buffer. For `0x75` and `0x73` the second word is not
established as one. A `0x75` map's second word is smaller than the entry count in
7,242 of the 50,958 maps of the population, so it is not a bound; a `0x73` map's
first word is 32 in every non-empty map of the population, so it is neither a
bucket count nor a buffer size that the entries are measured against. Neither is
compared with the length. The entry count is the length word and the entries are
that many records from the reference's offset, in every map form.

`0x73` is the only map whose length is the second word. The key and value
descriptors are the low and high halves of the auxiliary word, as for `0x71`.

`0x50` and `0x53` are inline arrays whose elements start at the field's offset.
The qualifier is the index of the element descriptor in the owning structure and
the auxiliary word is the element count. The element width is the descriptor's
own width; when the descriptor has an established opaque width, the elements are
kept at that width. The array fits when `count × stride` is no larger than the
field's extent; the rest of the extent is padding, not more elements. In the
population 702 of 706 `0x50` fields fill their extent exactly, and every `0x53`
field leaves at least four bytes over: an `0x53` field carries one word past the
elements, which equals the count in every sample of the population. That word is
not part of the elements and does not shift them, and the field's first element
binds a record in the one document whose `0x53` elements are references.

`0x54` is an inline array too, but its element storage does not start at the
field's offset, and where it starts is not established. Its one observed field
leaves eight bytes it cannot account for, and its two element records of
structure `0x6491710E` read coherently only when they start there: read from the
field's offset they give a map and an array with a length beyond a zero second
word and references to misaligned offsets, which is what an earlier version of
this decoder reported as three failed containers and four unresolved references
in `data.rpf` row 167; read eight bytes in, every reference binds an aligned
record and both floats are ordinary values. One document is not enough to place
the elements, so `0x54` is reported `unresolved` with its bytes kept, category
`inline_array_not_decoded`, and the arrays whose element descriptor is `0x54` are
reported unread.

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
`widthEvidence`, bit sets as `bytes` with `width`, `lane` and `bitsLow64`, and
map links with `decoded`, `available` and `unavailable`. Version 2 used the same
identifier for two different map representations, which is the compatibility
defect version 3 corrects. `leonida-forge.rbf0-document/1` is unchanged.

Both views carry the contract at the root: the JSON document's `schema` field and
the XML root element's `schema` attribute. A consumer must read it and reject a
contract it does not know, because the same element name carries different
representations across versions.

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
| `unresolvedReferenceExamples` | the resources that reported an unresolved reference, at most six |
| `truncatedDocumentExamples` | the resources a value limit cut short, at most six |

## Population

| Measure | PSIN | 0DRP | RBF0 |
| ------- | ---: | ---: | ---: |
| Resources carrying the form | 2,573 | 15,768 | 1,462 |
| Documents decoded | 2,570 | 15,768 | 1,462 |
| Documents partial | 3 | 0 | 0 |
| Undecodable | 0 | 0 | 0 |

19,803 recognised metadata resources, all of supported forms; the structural
status over them is 19,800 decoded, 3 partial, 0 failed. The 2,573 `PSIN`
documents are 2,517 `LSCH` and 56 `PMAP`, and the three partial documents are
`LSCH`.

## Limits

`data.rpf`, recursive, 23,075 rows. PSIN has 6,023 unresolved field values: 966
of type word `0x54`, whose element storage is not placed, `0x42` (4,337) and
`0x77` (720), whose width is not established. It has 1,205,785 opaque values
across 65 words, 79,291 bit sets wider than one 64-bit word, 1,040 map entries
whose record was not decoded, 141,507 kept array elements, 45 pools kept as
bytes, 23 unread containers (11 whose element descriptor is a bit set with no
count, in row 312, and 12 whose element descriptor is `0x53`, in row 667), 2
references that bind nowhere (both in `data.rpf` row 189, inside a `0x53` inline
array of references), 4 truncated pools, 2 truncated documents and 1 unsupported
block. `0DRP` has 0 unresolved values, 264,051 opaque values across 8 words, 725
kept array elements and 3 pools kept as bytes.

The three partial PSIN documents are the one that holds the 55-byte text pool
without a terminator (`data.rpf` row 338) and the two a node budget cut
(`data.rpf` rows 143 and 611, `0x2B9589F4.zmt` and `0xE46DFF45.zmt`).
