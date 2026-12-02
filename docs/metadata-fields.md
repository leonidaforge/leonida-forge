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

An opaque value carries `width`. It is never counted as an
interpreted value. A field whose type states no width at all stays `unresolved`
with a reason (`no_established_width`, `storage_narrower_than_type`,
`field_past_record`, `inline_array_not_decoded`).

## Widths

The type words below use `LSCH` vocabulary; `PMAP` stores its own kind and
qualifier bytes, so its values are not part of this table. Each width is a
storage extent, not a claim about the value.

| Type word | Width | What it is |
| --------- | ----: | ---------- |
| `0x14` | 4 | not interpreted |
| `0x0c` | 4 | not interpreted |
| `0x17` | 8 | not interpreted |
| `0x30` | 8 | not interpreted |
| `0x31` | 16 | not interpreted |
| `0x35` | 48 | not interpreted |
| `0x36` | 64 | not interpreted |
| `0x4b` | 4 | not interpreted |
| `0x0d` | 16 | not interpreted |
| `0x40` | 16 | not interpreted |
| `0x5a` and every qualifier of it | 8 | not interpreted |
| `0x76` | 16 | not interpreted |
| `0x0e4d`, `0x044d`, `0x084d`, `0x124d`, `0x1d4d`, `0x1e4d`, `0x0f4d` | 4 | not interpreted; every composite code whose low byte is `0x4d` |
| `0x014f`, `0x024f`, `0x034f`, `0x054f`, `0x064f`, `0x074f`, `0x0f4f` | 8 | not interpreted; every composite code whose low byte is `0x4f` |

The composite rule covers the two families the decoder reads. What the high byte
selects is unknown. A composite code outside the two families stays `unresolved`.

`0x77` is left unresolved because its stored width is not established.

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
`lane`, `bit_count` and `enumeration`. Nothing is cut: a set wider than one
64-bit word keeps every byte.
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
established as a bound or a buffer size, and it is not compared with the length.
The entry count is the length word, and the entries are that many records from
the reference's offset, in every map form.

`0x73` is the only map whose length is the second word. The key and value
descriptors are the low and high halves of the auxiliary word, as for `0x71`.

`0x50` and `0x53` are inline arrays whose elements start at the field's offset.
The qualifier is the index of the element descriptor in the owning structure and
the auxiliary word is the element count. The element width is the descriptor's
own width; when the descriptor has an established opaque width, the elements are
kept at that width. The array fits when `count × stride` is no larger than the
field's extent; the rest of the extent is padding, not more elements. An `0x53`
field carries one word past the elements; that word is not part of the elements
and does not shift them.

`0x54` is an inline array too, but its element storage does not start at the
field's offset, and where it starts is not established. It is reported
`unresolved` with its bytes kept, category `inline_array_not_decoded`, and the
arrays whose element descriptor is `0x54` are reported unread.

## Map entries

A map's entries are links into the block its reference names, not copies. A link
states `block`, `record`, `offset`, `structure` and `decoded`. `decoded` is false
when the target block was not read or the record lies past the decoded prefix, so
a structurally valid link never implies a decoded record. `available` and
`unavailable` count the links.

## Text pools

A `0x10` block is NUL-terminated strings. The block must end with a NUL; a block
that does not is reported as `text_not_terminated` rather than split on a guess.
Each part is decoded as UTF-8 when it is valid and kept as bytes when it is not.

## Schema

`leonida-forge.psin-document/4` and `leonida-forge.odrp-document/4` state the
representation they serialize: `opaque` values with `width`, bit sets as `bytes`
with `width`, `lane` and `bitsLow64`, and map links with `decoded`, `available`
and `unavailable`. Version 4 removes the width grade and the candidate source
list. Version 2 used the same identifier for two different map representations,
which is the compatibility defect version 3 corrects. `leonida-forge.rbf0-document/1`
is unchanged.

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
| `unknownFieldTypes[]` | unresolved values by complete type word, with extents, auxiliary words, owning structures, samples and resources |
| `opaqueFieldTypes[]` | opaque values by complete type word, with their width |
| `fieldKinds[]` | every stored field value by complete type word and representation |
| `containerFaultExamples` | one example resource per container fault category |
| `unresolvedReferenceExamples` | the resources that reported an unresolved reference, at most six |
| `truncatedDocumentExamples` | the resources a value limit cut short, at most six |
