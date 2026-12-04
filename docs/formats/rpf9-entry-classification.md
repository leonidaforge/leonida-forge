# RPF9 entry classification

How Leonida Forge decides what an entry is and what it can do with the entry.
This is application documentation. The format facts behind it are in the research
repository, `formats/containers/rpf9/entry-classification.md`: the type byte, the
storage shapes, the resource-header test and the extension rules.

The application keeps three properties apart, because they answer different
questions:

- **Identification** comes from the decoded head: a supported format, a resource
  container, a validated XML document, a named signature, or nothing recognised.
- **Capability** is what this application can dispatch to for that entry.
- **Declared asset class** is the extension the engine's type table assigns to
  the type id. It is a declaration about the loader, not evidence about the
  bytes, and it is reported separately from the payload claim.

## Capability

| Capability | Meaning |
| ---------- | ------- |
| `archive` | The archive commands open its table of contents |
| `structural` | A structural inspection, without field meaning |
| `text` | A document shown as text |
| `resource` | A resource container whose asset class is not identified |
| `bytes` | Bytes only, through the binary viewer |
| `unprobed` | No payload was read, so nothing is claimed |
| `unavailable` | Nothing can be decoded; the reason says why |

The capability is what the application dispatches on. The type is not: an entry
typed 0 whose payload is `PSIN` is `structural`, not `archive`.

## Outcome

Every entry ends an investigation with exactly one outcome. The counts therefore
add up to the entry count, and a census can account for every row.

| Outcome | Established |
| ------- | ----------- |
| `identified` | The payload's own framing was walked and the container named |
| `partially-identified` | Something about the payload, but not the container |
| `unresolved` | The payload was read and nothing in it was recognised |
| `undecodable` | The storage cannot be decoded |
| `transform-unavailable` | The payload is behind the transform and no key state is available |
| `malformed` | The metadata describing the payload is malformed |
| `not-probed` | No payload was read, so nothing about the bytes is established |
| `blocked` | The payload was reached and could not be read |

`partially-identified` covers a magic-only match such as `RPF9`, a resource
header whose page map was not read, and a payload that looks like XML without
parsing. A metadata pass reports every entry as `not-probed`: it never claims
that a payload was blocked. `blocked` is reserved for a payload that was reached
and could not be read.

## Listing state

`archive ls` reports `contents.state` without decoding a payload:

| State | Established |
| ----- | ----------- |
| `stored` | The stored bytes are the contents |
| `validated` | The chunk table and its sizes fit the entry; no chunk was decoded |
| `transform_key_missing` | The payload is transformed and no key state is available |
| `transform_available` | The payload is transformed and a key state is available |
| `unsupported_transform` | The transform's algorithm or descriptor is not supported |
| `unsupported_compression` | The storage cannot be decoded |
| `alternate_source` | The entry reads through a companion that was not opened |
| `malformed` | The metadata describing the payload is malformed |

`validated` separates framing from decoding. A row with a corrupt zlib stream is
reported as `validated` by the listing and fails when it is extracted or
verified. `decoded` means a read returned the payload, which `archive verify`
and extraction establish.

## Extension precedence

An extension is applied only when something establishes it. The precedence is
fixed:

1. the archive's own resolved name, kept exactly as found;
2. the engine's native extension for the type id;
3. a payload-derived extension, currently only `xml` for a document that parsed;
4. nothing, with a reason.

A native extension and a payload-derived extension are different properties. When
they disagree, the native extension is what the game would use, and the
disagreement is reported in `conflict` instead of being dropped. A native
extension is applied without being checked against the payload.

## Two passes

The classifier is used twice. A **metadata pass** enumerates every entry without
reading a payload. A **payload pass** reads the first decoded bytes of every
entry. They are separate investigations with separate checkpoints, because a
metadata checkpoint must never stand in for a payload one.

```sh
lforge debug archive census <root>.rpf --exe <executable> --recursive \
    --samples 3 --metadata-only
```

The payload pass is the same command without `--metadata-only`. The census
enters archives at any depth by default. Its `--max-depth`, `--max-archives`,
`--max-entries`, `--max-nested-bytes` and `--max-spool-bytes` options are
explicit investigation budgets; omitting them does not stop at a fixed count,
depth or nested payload size.

Each root has its own journal: one line per completed archive, written and
synced before the run moves on. A line is keyed by a SHA-256 over the schema, the
rule set, the registry build, the scan mode, every limit, the scanner digest and
the root's size, modification time and end digests.

## Recursive archive traversal

`archive ls`, `archive search`, `archive inspect` and `archive extract` follow
the native table of contents into archives stored in archive entries. With
`--recursive`, the default is the complete reachable tree. `--depth N` is an
explicit scope, not a hidden ceiling, and it counts archive entries entered
from the selected archive. `--limit`, `--offset` and inspection samples bound
only what is reported; they never change `traversal_complete`.

The desktop explorer follows the same complete-tree default. It opens nested
archives to any depth, holds a stored one as a view of its parent and spools a
decoded one to anonymous temporary storage. The file-read and materialization
budgets apply to reading an entry, not to navigating into an archive.

A branch that cannot be read is listed in `skipped`, and a report-limit stop is
reported separately. Aliased or repeated archive rows keep their own canonical
paths; traversal does not deduplicate by payload hash or byte identity. The
native table of contents remains the only source of entries. A line cut short by an
interruption is repaired at the next append, and a root interrupted at archive
`N` resumes at archive `N`. A summary is written beside its target and renamed
into place only after its own write finished. A stopped or failed census still
publishes what it counted and exits non-zero; the driver deletes that summary
instead of merging it.

Only a completed run is merged and quoted. A journal written by a different
build, budget or mode is re-run rather than reused, so a count cannot mix two
scans.

## Where the code lives

| Layer | Path |
| ----- | ---- |
| Classification, capability and outcome | `crates/core/src/classify.rs` |
| Contents state for a listing | `crates/core/src/access.rs` |
| Census walk, journals and summaries | `apps/cli/src/census.rs` |
| Explorer naming | `crates/core/src/registry` and `apps/desktop/src/files` |

The classification is written once. The CLI, JSON, XML and the desktop viewer
read the same result rather than deriving their own.

## Tests

`apps/cli/tests/census.rs` covers outcome accounting, the `not-probed` metadata
pass, the rejection path and the checkpoint identity. `apps/cli/tests/extract.rs`
covers the difference between a validated table and a decoded payload.

Format facts and evidence stay in the research repository. Update this document
when the classification model changes; update the research document when what
the bytes show changes.
