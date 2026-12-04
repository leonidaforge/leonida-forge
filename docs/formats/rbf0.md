# RBF0 metadata decoding

RBF0 is the second metadata encoding a type 11 row can hold. This document
describes how Leonida Forge decodes it, where the code lives, and what the
decoder was validated against. The format itself is specified in the research
repository (`formats/metadata/rbf0`); this document is about the implementation.
The third form, the `0DRP` resource, has its own document (`odrp.md`).

## Where the code lives

| Layer | Path | Responsibility |
| ----- | ---- | -------------- |
| Grammar and model | `crates/rage9/src/rbf0/mod.rs` | Header, tokens, limits, errors, `decode`/`parse` |
| Document tree | `crates/rage9/src/rbf0/tree.rs` | `Document`, `Element`, `Node`, `Field`, `Attribute`, `Value`, `Text` |
| JSON and XML views | `crates/core/src/rbf0.rs` | `document_json`, `document_xml`, `counts` |
| Shared metadata API | `crates/core/src/metadata.rs` | One `Document` over PSIN and RBF0, chosen by signature |
| CLI | `apps/cli/src/inspect.rs` | `--metadata-output`, `--metadata-xml` |
| Desktop | `apps/desktop/src/viewers/metadata` | The existing Metadata Viewer |
| Validation harness | `crates/rage9/examples/rbf0_population.rs` | Decodes every reachable payload and tallies outcomes |

The decoder exists once. The CLI, the desktop and the exporter drive the same
`lforge_core::metadata` API; none of them parses RBF0 itself.

## The document model

`rbf0::decode` returns a `rbf0::Document`. It keeps the document as the bytes
describe it:

- `names` — the document's own name table, in definition order, with the offset,
  length and SHA-256 of each definition.
- `root` — an `Element`, which holds its 12-bit name index, the `u32` reserved
  word, its counted `attributes`, its `children` in document order, and the
  offsets its token starts at and its terminator ends at.
- Children are a `Node`: a nested `Element`, a `Field` (a value in a body
  position) or a `Text` node.
- A `Value` is one of four forms: `Number` (classes 1 and 4, with the bytes the
  token stores), `Zero` (classes 2 and 3, no bytes), `Fixed` (class 5, twelve
  bytes) or `Bytes` (class 6, a declared length and its bytes).

Nothing is renamed and nothing is inferred that the bytes do not carry. The two
number classes expose the reading the population establishes —
`Value::integer` for class 1 and `Value::float` for class 4 — while `bytes()`
stays available on every value, so a caller can always work from the payload
rather than from the reading.

Text is kept as stored. `Text::text` splits the one trailing NUL a text node
carries and reports whether it was there; `Value::text` splits nothing, because
a length-prefixed value carries no terminator, so a NUL it ends with is part of
the value. Bytes that are not UTF-8 are reported as hex rather than lossily
decoded. A name that is not UTF-8 is absent from the name table rather than
empty, and its definition keeps the length and digest of the bytes it read.

### Numbers a consumer cannot hold

Class 1 yields `integer`, the two's-complement reading as `unsigned`, and, past
2^53 − 1 where a JSON number stops being exact, `integerText` with the exact
digits. Class 4 yields `float`, or `float: null` beside `floatText` of `NaN`,
`Infinity` or `-Infinity`. A value whose bytes a read limit dropped carries
`omitted: true` and its declared length, never an empty string.

The validated population reaches none of the last three cases: its class-1
integers span −2,125,891,426 to 4,289,044,108 and all 39,291 class-4 doubles are
finite, so `integerText` and `floatText` are exercised by the unit tests alone.
The `unsigned` reading does appear in exports.

### Decoding status

`Document::status` is one of three:

| Status | Meaning |
| ------ | ------- |
| `decoded` | The root element ended the payload |
| `partial` | The root element decoded, but bytes follow it (`trailing` counts them) |
| `failed` | The parse stopped; `failure` names the kind, the stage, the offset and the reason |

A failure never discards what was already read. The parser keeps open elements
on an explicit stack, so a body it cannot follow closes them where it stopped
and returns the tree it reached.

### Limits

`rbf0::Limits` is caller-owned: `max_depth`, `max_names`, `max_elements`,
`max_value_len` and `max_text` default to accepting everything the payload
represents, and a caller may pass lower values. Every read is bounds-checked and
every length is checked against the bytes that remain before it is used, so a
hostile payload cannot read outside its buffer or overflow an offset.

The parser keeps open elements on an explicit stack, so nesting depth is not a
recursion or drop-stack risk. The population nests to 35.

## Shared metadata API

`lforge_core::metadata::decode` reads a payload and returns
`metadata::Document::{Pso, Rbf0}` from the payload's signature. The enum exposes:

- `format()` — `pso` or `rbf0`.
- `status()` — the decoding status in one vocabulary for both formats.
- `summary()` — a one-line statement of what the document holds.
- `counts_json()` — counts in a shape both formats share.
- `document_json(names, sample)` — the whole document.
- `document_xml(source)` — the whole document, with provenance. An `RBF0`
  document stores its own names, so the shared name catalog is not passed. The
  root element carries `generator` and `schema`, so a reader can tell a
  generated document from a textual resource the game ships and can reject a
  contract it does not know.
- `schema()` — `leonida-forge.psin-document/3` or
  `leonida-forge.rbf0-document/1`.

The PSIN representation is unchanged: its hashes stay the identity and a name
table only ever adds candidates beside them. RBF0 keeps the names the payload
stores. Neither format is flattened into the other's shape, and existing PSIN
consumers read exactly what they read before.

## CLI

RBF0 uses the metadata workflow PSIN already had; there are no RBF0-specific
commands.

```text
lforge archive inspect <archive> --enter row:N --row R --metadata-output doc.json
lforge debug archive inspect <archive> --enter row:N --row R --metadata-output doc.xml --metadata-xml
```

`--enter` reaches a nested archive, `--row` selects the row, and the canonical
resource path in `source.resource` is unchanged by the format. The export names
its format and status in `source`, and the document carries the format's own
schema id, so an RBF0 export is never mistaken for a PSIN one.

`lforge debug archive inspect` without `--metadata-output` reports the same summary it
always has: header form, name count, element count, depth, value tokens per
class, string statistics and name digests. It does not print names or text.

## Desktop

`opens_as_metadata` accepts a classification whose `format_id` is `psin`, `rbf0`
or `meta-resource`, and the metadata arm stays ahead of the text arm, so a
payload this build reads structurally is never claimed by the byte-level text
check.

The Metadata Viewer decodes either format into the same rows:

- an element row per element, with its name, attribute count and child count,
  expanding into its attributes and then its body in document order;
- attribute rows prefixed `@`, a value row per named value, and a `text` row per
  text node;
- a `name table` group listing the document's definitions, showing a name that
  is not UTF-8 as such rather than as an empty entry;
- a `notes` group for the decoder's diagnostics, and a warning row when the
  parse stopped or bytes follow the root element.

Rows stay bounded (`MAX_ROWS` 200,000, 512 children per element) so a 68,000
element document opens without stalling the window. Filtering, collapsing,
keyboard selection and copy work as they do for PSIN. The status line reports
`N names in the document` for RBF0 where it reports `N hashes named` for PSIN,
because the two formats name themselves differently.

The Binary Inspector still opens the same payload as bytes through File → Open,
and the Text Viewer stays reserved for payloads that are text.

## Validation

`crates/rage9/examples/rbf0_population.rs` walks archives the way the CLI does,
decodes every payload whose first four bytes are the magic, and tallies the
outcomes. It writes no document out and prints no name unless asked.

```text
cargo build --release -p lforge-rage9 --example rbf0_population
target/release/examples/rbf0_population "<GAME_ROOT>/data.rpf" \
    --executable "<GAME_ROOT>/<game executable>" --recursive --values
```

## Remaining limits

- Type 2 and type 3 values store no bytes. Their meaning cannot be recovered
  from the document.
- The meaning of a value's number or text is not established. The decoder
  reports storage, not semantics.
- A text node is shown as text only when it is UTF-8; 30 of the 287,297 are not.
- A payload larger than the caller's read bound is refused rather than opened.
  The CLI reads whole payloads. `MAX_METADATA` is `u32::MAX`, the RPF9 length
  field's representation bound, not a policy cap.
- Token classes 7 to 14 were not observed. A payload with one stops the parse
  and keeps what came before it.

## Deliberately out of scope

Decoding of `PSIN`/`LSCH` instance data, undefined `PSIN`/`LSCH` block
interpretation, general metadata name discovery, the `PMAP` family (see
`pmap.md`), and any exporter or website schema change.
