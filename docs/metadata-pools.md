# Metadata pools

A `PSIN` container and a `0DRP` resource store the same self-describing tables. A
block of a document is either whole records of a structure the schema defines, or
a pool of elements. This document is how Leonida Forge reads the pools: which
element widths it accepts, how it reports an element it does not read, and how a
block of array headers is validated.

The format facts are in the research repository
(`formats/metadata/psin/README.md`, `formats/metadata/odrp/README.md`); this file
is the implementation. The field and container rules are in
[`metadata-fields.md`](metadata-fields.md).

## What a block holds

| Block content | When | Reported as |
| ------------- | ---- | ----------- |
| `Records` | the block's type names a structure, and the length is a whole number of its records | records |
| `Pool` | the block's type is a text, hash, word or reference pool | pool entries |
| `Elements` | the block's type establishes an element width, and every element reads as a scalar | elements |
| `Words` | the block's type establishes an element width, and the element value is not read | elements, value not established |
| `ArrayHeaders` | the block's type is `0x5c` and every header validates | array headers |
| `Unsupported` | none of the above | the type, the length and the reason |

A block type is not a field type. `0x10` is a text pool and a one-byte field,
`0x16` is an eight-byte word pool and a four-byte field, and `0x4d` is a four-byte
pool and an eight-byte field. `pool_element_width` therefore has its own table.

Divisibility is a necessary check, not a proof. A **wrong** width can divide every
stored block length, and the block would then be read with the wrong element count.
So every width carries the evidence it rests on, and that grade is reported with
the block as `widthEvidence`:

| Type | Width | Grade | Evidence |
| ---- | ----: | ----- | -------- |
| `0x5c` | 16 | `verified` | the header layout every one of the 3,412 stored elements states consistently, and every reference every one of them carries binds a span inside the block it names |
| `0x01` | 1 | `fieldWidth` | the field type table assigns one byte; 2,895 headers of one resource tile such a pool at a stride of one byte, which corroborates the width but is a property of that resource, not a check the decoder can repeat — at width 1 the alignment test cannot fail |
| `0x08` | 8 | `fieldWidth` | the field type table assigns eight bytes; every length divides |
| `0x11` | 1 | `fieldWidth` | the field table assigns one byte |
| `0x15` | 4 | `fieldWidth` | the field table assigns four bytes |
| `0x21` | 4 | `fieldWidth` | the field table assigns four bytes |
| `0x32` | 12 | `fieldWidth` | the field table assigns twelve bytes |
| `0x34` | 16 | `fieldWidth` | the field table assigns sixteen bytes |
| `0x44` | 16 | `fieldWidth` | the field table assigns sixteen bytes |
| `0x52` | 16 | `fieldWidth` | the field table assigns sixteen bytes |
| `0x4d` | 4 | `divisor` | the field table assigns eight bytes and four stored blocks are not divisible by eight |
| `0x4f` | 8 | `divisor` | the field table states eight bytes for qualifier `5` and sixteen for `0f`; every stored pool carries qualifier `0`, so neither entry applies and the length decides |
| `0x30` | 8 | `population` | 38,291 fields occupy eight bytes and the 578 wider slots are zero past eight; the one stored block is 64 bytes, a whole number of eight-byte elements |
| `0x31` | 16 | `population` | all 38,876 fields occupy sixteen bytes, and bytes eight to fifteen are nonzero in 24,340 of them |
| `0x33` | 16 | `fieldWidth` | the field table assigns the three-component form sixteen bytes |
| `0x61` | 2 | `fieldWidth` | all 10,099 fields occupy two bytes; the auxiliary word names an enumeration |
| `0x17` | 8 | `divisor` | not in the field table; 326 stored blocks divide by eight and not all by sixteen, and one block examined holds 8-byte values |
| `0x42` | 8 | `divisor` | the reference width the resource form states, taken as the pool's |

A block whose length is not a whole number of its type's width is refused, so a
wrong entry cannot misread a block it does not divide. Nothing stronger is claimed:
a `divisor` width is a candidate, not an established layout, and the block's bytes
are preserved so a later reading can replace it.

`verified` is reserved for a layout the decoder re-checks on every element of every
block of that type. Only `0x5c` meets that bar, because `array_headers` validates
each stored element and each reference it carries. A width that no stored length
can contradict — width 1 above all — is `fieldWidth`: the evidence is the field
table, not a test that passed.

## The shared reader

`lforge_rage9::psin::pso::element_pool` reads an element pool for both forms. The
resource form and the container form call it from their own block readers, so one
pool cannot be read two ways. Everything it accepts is checked per block:

- the length divides by the element width;
- an array-header pool states the same count and capacity in every element, no
  count exceeds `0x100000`, and a null reference accompanies a zero count only;
- every non-null header reference names a block whose element width is established,
  and the span it states — `offset + count × stride` of that target — fits inside
  that block. An offset alone is not enough: a count can run past the end of the
  block it starts in.

The offset is read in 64 bits and the product is checked, so a large count or a
high offset cannot wrap into a binding span.

### The pool layout and the field layout

An array header in a pool is `{u32 count, u32 capacity, u64 reference}` — 16 bytes,
read by `array_headers`. **This pass changed the field reading to match it.** A
`0x5c` or `0x75` field had been read as `{u16 length, u16 capacity, u64 reference,
u32 tail}`, which took the capacity from the length's high half — always zero below
65,536 — and started the reference four bytes early. Every non-empty field of those
two types therefore stated a length that disagreed with a zero capacity and named a
reference that bound nowhere: 106,192 arrays and 8,122 maps, and 71,030 unresolved
references in `data.rpf` alone.

The bytes settle it. A `0x5c` field whose header is `CD 01 00 00 CD 01 00 00 02 00
C0 05 …` states a length of 461, a capacity of 461 and a reference at byte eight; a
`0x75` map field states 2 entries and 20 buckets, which only a pair of 32-bit words
can express. The container form, the resource form and the pool element now read one
layout for these two codes. `0x52` keeps `{u64 reference, u16 length, u16 capacity,
u32 tail}` and `0x71` keeps `{u64 one, u64 reference, u16 length, u16 capacity, u32
tail}`; both are corroborated by the population.

The length is how many elements the array holds and the capacity how many its buffer
holds. A length within the capacity is read; a length **beyond** it is reported. For
a `0x75` map the two words are different quantities — entries and buckets — and are
never compared. A `0x71` map that holds nothing is an all-zero header, so its count
is read before its leading `one` word is checked.

A block that fails any of these keeps its bytes and states why, as
`Content::Words` plus a document issue — never silently as a word pool. Equality of
the two header length words is a property of every observed header, not a proven
format invariant, so a block that disagrees is demoted and reported rather than
called malformed.

The element budget bounds how many elements are decoded. A pool is cut by what the
document budget has left and by the per-pool limit; the decoded prefix is kept, the
document records that the first *n* elements were decoded, and the budget is not
charged for a read it refused.

## What a status means

`Document::status()` is the one rule per form, and both forms apply the same one:
the CLI, JSON, XML and the viewer all read it rather than derive their own.

- `decoded` — every block was read to its full extent, no block is unsupported, no
  decoded pool or container is shorter than its element or entry count, the copied
  header's counts match where the form copies one, and no read was cut by the node
  budget. An element width that is only a `divisor` candidate does not by itself
  make a document partial: the boundaries are established and the bytes are
  accounted for.
- `partial` — a block was not read, a decoded pool or container stops short of its
  element or entry count, the read was truncated by the node budget, or the copied
  header disagrees with the tables. A truncated read is never `decoded`: one
  document in `data.rpf` said `decoded` while its own counters said otherwise, and
  the status now includes the truncation.
- `failed` — the block table is empty when the header declares blocks.

A note in `issues` records an anomaly in a block that was read whole — alignment
padding that is not zero, a header pool kept as stored rather than demoted, a
prefix cut by a limit. A note does not change the verdict; what the note describes
is visible in the counts below, and the note itself is reported with the document.

One condition differs between the forms, and it is stated rather than shared: the
container form decodes every reference its blocks store, so a reference that binds
nowhere makes it partial. The resource form counts those references instead — they
are inside decoded records and their target is what failed, not the block — and
reports the count beside the status.

Because a document can be `decoded` while holding values whose meaning is unknown,
the counts state what was read:

| Field | Meaning |
| ----- | ------- |
| `records` / `recordsDecoded` | structure records the blocks hold, and the ones read |
| `elements` / `elementsDecoded` | pool elements the blocks hold, and the ones read |
| `valueKind: "not established"` | the element boundaries are known and the values are not |
| `widthEvidence: "divisor"` | the element width rests on divisibility alone |
| `opaquePools` | blocks whose element values are kept as bytes and not read |
| `truncatedPools` | pool blocks whose decoded prefix is shorter than their element count |
| `undecodedContainers` | arrays and maps whose span resolved and whose elements or entries were not read |
| `containerFaults` | the same containers by stable failure category |
| `arrays` / `arraysDecoded` | arrays the records hold, and the ones whose elements were read |
| `maps` / `mapsDecoded` | maps the records hold, and the ones whose entries were read |
| `arraysEmptyUnknownType` | empty arrays whose element type no width is established for |
| `arrayElements` / `arrayElementsKept` | elements read from arrays, and elements whose stride is established and whose value is kept |
| `unresolvedReferences` | references, text values and container spans that bind nowhere |

A `Words` block, an undecoded array element and a budget-omitted prefix are
therefore visible as such and never counted as interpreted values. What a value
*means* is never claimed by any of them.

The last four count what was reached and not read, so a document can be `decoded`
— every block read to its full extent — and still state that 3,884 of its
containers hold element types the schema does not decode. Folding that into
`status` would make a structural verdict depend on how much of the *field* schema
is established, and would hide the pools behind it; the counters keep the two
apart. One builder writes them per form (`pso::counts_object`,
`odrp::counts_object`), so the document JSON, the summary line, the XML and
`--storage` cannot disagree about a count. The XML states them in the resource
form's root `<meta>` attributes and in the container form's `<counts>` element.

## CLI

```text
lforge debug names metadata inventory <root> --exe <exe> --output <file> \
    --recursive --storage
lforge debug archive inspect <archive> --row <n> --exe <exe> --block-table \
    --metadata-output <file>
lforge debug archive inspect <archive> --row <n> --exe <exe> --sample <n> \
    --metadata-output <file> [--metadata-xml]
```

`--storage` adds `storage` to the inventory document: per format, the block kinds,
the unsupported blocks grouped by type word, the values no width is established for,
the container failures by category, and the completeness counts. It reads those
numbers from the document counts rather than walking the values a second time.

Every diagnostic aggregates by a **stable category**, and the per-occurrence text is
kept beside it rather than used as the key:

| Diagnostic | Key | Detail kept |
| ---------- | --- | ----------- |
| `unsupportedTypes[].categories` | the refusal category (`no_element_width`, `not_whole_elements`, `text_not_terminated`, `not_whole_records`, `zero_record_size`, `budget_refused`, `not_decoded`) | `reasons`, at most twelve distinct texts per type |
| `unknownFieldTypes[]` | the complete type word and the reason (`no_established_width`, `storage_narrower_than_type`, `field_past_record`, `inline_array_not_decoded`) | the type word, its code and qualifier, its extents, its auxiliary words, its owning structures, whether each wider slot is zero past the width, and up to four sample bytes and resources |
| `opaqueFieldTypes[]` | the complete type word | the stored width and what the width rests on |
| `fieldKinds[]` | the complete type word | every stored field value of that word by representation (`scalar`, `enum`, `bitset`, `array`, `map`, `structure`, `reference`, `text`, `text_slot`, `opaque`, `unresolved`) |
| `containerFaults` | the fault category | the fault text is in the document |

A count keyed by the whole error message would never aggregate: the message carries
the numbers of one occurrence, so every occurrence is its own key. That defect is
what an earlier report of this population had, and the categories exist to end it.

`--block-table` lists every block of one document with its storage class and no
records, so a document of 192,488 records can be examined block by block. Without
it, `--sample` bounds both which blocks carry their contents and which records are
written.

## What the documents state

JSON, per block:

```json
{ "index": 94, "type": "0x0000005C", "kind": "array_headers",
  "elementType": "0x005C", "width": 16, "widthEvidence": "verified",
  "total": 517, "decoded": 517,
  "headers": [ { "count": 50, "capacity": 50, "reference": "0x00000002E100004B",
                 "block": 75, "offset": 11792 } ] }

{ "index": 42, "type": "0x00000031", "kind": "elements",
  "elementType": "0x0031", "width": 16, "widthEvidence": "divisor",
  "total": 48, "decoded": 48, "valueKind": "not established",
  "first": ["00000042000000420000000000000000"] }
```

XML states the same facts as attributes on the block element. The element type is
`elementType`, never `type`: the block element already carries its own `type`, and
a second attribute of that name would make the document invalid. `first` is the
first eight elements only, so a report never grows with the block.

Neither form gained a schema version. A consumer that switches on `kind` sees two
additions, `elements` with `valueKind` and `widthEvidence`, and `array_headers`; a
consumer that reads `type`/`offset`/`length` sees exactly what it saw before. The
counts gained `elements` and `elementsDecoded`, and the resource form no longer
counts pool elements as records.

One value representation did change, and a consumer of it has to be updated: a
map's `entries` used to be a `records` array of whole entry records and is now the
`structure`, `stride` and `links` shape an array of structures already used. The
records themselves are unchanged and are still in the document, once, as the
content of the block the map names; only the second copy is gone. XML states the
same as `<entry index block offset record/>` elements instead of nested `<record>`
elements. The reason is not size but correctness: as copies, a map's entries
doubled every container inside them in the counts and expanded a map stored in an
entry record on every reach.

## Desktop

The Metadata Viewer lists a block as before and shows what it holds:

| Content | Label | Detail |
| ------- | ----- | ------ |
| `Elements` | `block N · type 0x0031` | `48 × 16 B elements (divisor) · 48 decoded` |
| `Words` | `block N · type 0x0031` | `… · value not established` |
| `ArrayHeaders` | `block N · array headers` | `type 0x005C (verified) · 517 headers · 517 decoded` |

Expanding a `Words` block lists its elements as stored bytes; expanding an
`ArrayHeaders` block lists each header's count, capacity and the block and offset
its reference names. Both are bounded by `MAX_CHILDREN` and say how many rows were
not listed.

Records show their compound values the same way, and each of the four outcomes has
its own row:

| Value | Field row detail |
| ----- | ---------------- |
| array of scalars | `array[n] of type 0x0015 · n values`, each element a row |
| array of kept elements | `array[n] of 0x004D at 4 B (divisor) · n elements kept, value not established`, each element its stored bytes |
| empty array | `array[0] and holds nothing · element type 0x0030` |
| array that was not read | `array[n] · <category>: <detail>` in the warning tone |
| map | `map[n] of entries 0x00000105 · n entries`, each entry a row naming the record the block holds |
| embedded record | `structure 0x…`, its fields one level deeper |

Search, copy, expansion and collapse work on these rows as on any other, and a
row that was not read says so rather than showing an empty list.

## What was measured

`data.rpf`, every row of every archive, entered recursively. This table is the
pool review's own pair of runs and predates the PMAP decoder; the current totals
are stated after it.

| | before | after |
| - | -----: | ----: |
| Documents decoded whole | 19,675 | 19,716 |
| Documents partial | 72 | 31 |
| Unsupported blocks, `PSIN` | 97 | 31 |
| Unsupported blocks, `0DRP` | 4 | 0 |
| Blocks read as element pools, `PSIN` | 0 | 96 |
| Blocks read as element pools, `0DRP` | 3 | 7 |

The current walk over the same population reports 19,800 documents decoded and
three partial, all `LSCH`; the difference from the row above is later decoder
work, not this review.

The one `PSIN` block that remains is a `0x30` block of 64 bytes, stored once in the
whole population. A single length admits every divisor it has, so no width is
established for it.

Reviewing the pool reader found a second class the earlier measurement hid. A typed
pool whose own bytes do not divide into it — `0x10` text that is not
NUL-terminated printable ASCII, or a sized pool whose length is not a whole number
of its stride — used to be handed back as an empty pool: no reason, no counter, and
the document still `decoded`. It is now reported as a block that was not read. Over
the population that is 30 `0x10` blocks and 30 documents that move from `decoded` to
`partial`: the review's own run reported 19,716 decoded and 31 partial, not 19,746
and 1.

The rows account for every resource the walk recognized:

| Count | Value |
| ----- | ----: |
| Rows in every archive, entered recursively | 23,075 |
| `0DRP` rows | 15,768 |
| `RBF0` rows | 1,462 |
| `PSIN`/`LSCH` rows | 2,517 |
| `PSIN`/`PMAP` rows | 56 |
| Recognized metadata resources, all three signatures | 19,803 |
| Containers the walk does not open | 0 |
| Documents decoded or partial | 19,803 |

Every recognized resource is a supported form: 19,803 = 2,517 `LSCH` + 56
`PMAP` + 1,462 `RBF0` + 15,768 `0DRP`. The
earlier figure of 19,675 decoded came from the same walk before pool decoding;
72 documents were partial then, 30 of which the pool-shape review made visible
rather than fixed away.

The completeness counters over the same population, per format:

| | `PSIN` | `0DRP` |
| - | -----: | -----: |
| `undecodedContainers` | 169,313 | 4,745 |
| `unresolvedReferences` | 71,030 | 0 |
| `opaquePools` | 44 | 3 |
| `truncatedPools` | 0 | 0 |

No pool in either form was cut short: every pool that was read was read whole.

Two resources in numbers, whole document:

| | `0x803E392C.zmt` | `0x4709429E5EA758D5` (`0DRP`) |
| - | ---------------: | ---------------------------: |
| Status | `decoded` | `decoded` |
| Records | 2,055 | 192,488 |
| Pool elements | 12,637 | 98,920 |
| `opaquePools` | 1 | 3 |
| `undecodedContainers` | 3,884 | 4,745 |
| `unresolvedReferences` | 2,921 | 0 |
| `truncatedPools` | 0 | 0 |

A bounded scan of `packs.rpf` — 30,000 rows, 40 nested archives, truncated by the
row budget — found two further types, and the same reading settles one of them:

| Type | Blocks in the scanned rows | Lengths | Outcome |
| ---- | -------------------------: | ------- | ------- |
| `0x17` | 326 | 1,600 … 28,800, all divisible by 8 and not all by 16 | read as 8-byte elements |
| `0x13` | 254 | 1,536 … 23,552, all divisible by 4 | **not read**: the element is either 2 or 4 bytes |

`0x13` stays unsupported because its own bytes do not choose. Its values repeat in
runs of equal `u16`, so a block divides into 4-byte elements whose halves are equal
in 86.7% of cases, or into 2-byte elements whose neighbours are equal in 86.0% of
cases. The field code of the same value is a `u16`, the divisor of every length is
4, and neither settles it. What would: an array whose element descriptor is `0x13`
and whose stated count divides the block's length exactly.

An illustrative pair of resources:

| Resource | Before | After |
| -------- | ------ | ----- |
| `data.rpf!0xAFD1D892.zmt` | 4 unsupported blocks, status `partial` | 186 blocks, 0 unsupported, status `decoded`; its `0x5c` block reads as 517 array headers |
| `data.rpf!0x98531060A2A91C59.rpf!0x803E392C.zmt` | 4 unsupported blocks | 11 blocks, 0 unsupported, status `decoded`; its `0x5c` block reads as 2,895 headers whose spans tile the `0x01` byte pool |

## Compound values (2026-11-29)

An array's elements and a map's entries are now read. The rule is stated once and
both forms call it, so a pool cannot mean two things in two documents:

1. The element descriptor is the field the array names; a map's key and value
   descriptors are the halves of its auxiliary word. An index that names no
   descriptor field is `descriptor_missing`.
2. A structure element requires the target block to be that structure's block, the
   offset to be a whole record, and `count` whole records are linked in place.
3. Any other element type is read at a stride the target block establishes, because
   the block is where the bytes are: its own pool width first, then the element
   descriptor's field-table width where the block establishes none, then the
   block's typed-pool stride where neither does. Nothing is derived from
   `block length / count`, which has a solution for every divisor, and no width is
   chosen because it happens to fit before another one is tried. `0x4d` is the case
   that makes the order matter: a field of that code is eight bytes and a pool of it
   four, so an array of `0x4d` elements in a four-byte pool has four-byte elements.
4. The elements are read as values only when a reader consumes exactly that stride,
   so a `divisor`-grade width never becomes a scalar claim. A four-byte `0x4d` pool
   keeps its bytes rather than reading eight-byte hashes out of four-byte words.
5. A descriptor that states another width than its block is stated as a note on the
   document. It is not a fault: the block is the storage, and the disagreement is
   the schema's.
6. When the span is shorter than the count states, the elements are read until the
   block ends and the read is recorded as a truncation.

Four outcomes are kept apart and counted apart: elements read, elements **kept**
(stride established, value not), **empty** (nothing to read, the element word is
still kept), and not read at all (a fault with a stable category). An empty array
of an uninterpreted element type is not a decoding failure; an array of one that
holds elements is.

A map's entries are the records of the block its reference names, and the model
holds them as links: the offset, the record index and the structure, beside the
entry count. Reading the same records into the map as well would decode every
value inside them a second time, and a map stored in an entry record would expand
again on every reach. That is measurable, not theoretical: one resource reaches 64
maps through 64-entry records and repeated the same blocks until the node budget
stopped it, which is where the two `budget_refused` containers and most of the
counted elements came from. The entries are links now, the block's records hold the
values once, and the counters count each container once. Every non-empty map in the
sampled population points at a block this decoder reads as whole records, which is
why no entry value is lost by that representation.

`Content` gained no variant for this. A fault is `ContainerFault { kind, detail }`:
`kind` is the aggregation key, `detail` carries the numbers of the one occurrence,
and `Display` writes them together so a message stays as readable as before.

### What changed in the numbers

`data.rpf`, every row of every archive, entered recursively:

| | `PSIN` before | `PSIN` after | `0DRP` before | `0DRP` after |
| - | ------------: | -----------: | ------------: | -----------: |
| `undecodedContainers` | 169,313 | 14 | 4,745 | 0 |
| `unresolvedReferences` | 71,030 | 0 | 0 | 0 |
| arrays read | — | 1,730,454 / 1,730,468 | — | 1,072,599 / 1,072,599 |
| maps read | — | 117,881 / 117,881 | — | 14,508 / 14,508 |
| array elements read | — | 7,104,459 | — | 15,082,369 |
| array elements kept | — | 26,622 | — | 725 |
| empty arrays of an uninterpreted type | — | 29,129 | — | 4,199 |

The array, map and element counts are lower than the first report of this pass
because that report counted a map's entries a second time: an entry block is also a
block of records, so every container inside it was counted once as block content and
once per map reaching it. The values were never read twice — the block's records are
the map's entries — but the counters said they were. With the entries as links the
population reads 1,730,454 arrays and 117,881 maps in `PSIN` and 1,072,599 arrays and
14,508 maps in `0DRP`, and the 2 containers the value budget refused are gone with
the duplication that caused them.

The 14 containers left in `PSIN` are arrays whose element type is `0x30`; its
width is established by neither vocabulary, so they are reported with their type
word and their length. Two documents moved from `decoded` to `partial` in this pass:
one whose copied header disagrees with its tables, and one whose read the node
budget cut. That pass reported 19,713 documents `decoded` and 34 `partial`, none
failed; the current walk reports 19,800 and three, the three being `LSCH`.

## Limits

- A `Words` block states its width and keeps its prefix; the element value is not
  established and the model does not claim one.
- One block is unsupported in `data.rpf`: a 55-byte `0x10` text pool that does
  not end with a NUL. The other 30 text pools that were refused for printable
  ASCII are read, because the rule now accepts UTF-8 and keeps a non-UTF-8 part
  as bytes.
- The element types `0x14`, `0x17`, `0x30`, `0x31`, `0x35`, `0x36`, `0x4b`,
  `0x5a`, `0x61`, `0x73`, `0x76` and the `0x4d`/`0x4f` family with a non-zero
  second byte (`0x0e4d`, `0x054f`, `0x124d`, …) have established
  representations now; see [`metadata-fields.md`](metadata-fields.md). **The
  earlier claim that 1,571,720 values in `data.rpf` are unresolved is
  superseded**: 1,205,785 are opaque with an established width, 6,023 are
  unresolved, and the rest are interpreted.
- The inline-array code `0x54` is not read. Its element storage does not start at
  the field's offset and nothing observed places it: an earlier version of this
  decoder read the elements from the field's offset and was wrong, which produced
  three failed containers and four unresolved references in one document. The
  966 `0x54` values keep their bytes. `0x53` is read: its elements start at the
  field's offset and one word past them repeats the count.
- A bit set keeps every byte. The earlier claim that every observed bit set
  declares 1 to 32 bits and occupies four bytes is **superseded**: the
  population contains sets of 205 bits in 28 bytes, and 79,291 PSIN sets are
  wider than one 64-bit word.
- A `0DRP` document's `0x44` 16-byte text slot still holds bytes no string can be
  read from.
- The node budget bounds one document's values. A document that exceeds it reports
  the blocks it cut, and its status is `partial` — `truncated` states the same fact
  in the document JSON and XML.
