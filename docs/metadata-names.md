# Metadata names

A decoded `PSIN` container or `0DRP` resource stores its structure, field,
enumeration and member names as 32-bit hashes. This document is how Leonida
Forge names them: the pieces that exist, the files the workflow writes, the
population it measures and what the four resolution states mean.

The format facts behind it are in the research repository
(`formats/metadata/identifiers.md`). This file is the implementation. What a
block of a document holds, and which pool element widths the decoder accepts, is
in [`metadata-pools.md`](metadata-pools.md).

## Pieces

| Where | What |
| ----- | ---- |
| `crates/rage9/src/schema/hash.rs` | `Domain` (which hash a name is hashed for) and `identifier_hash`, the case-sensitive Jenkins one-at-a-time |
| `crates/rage9/src/schema/inventory.rs` | `Inventory`: the identifiers a corpus of decoded documents stores, with category, occurrences, owners and resources |
| `crates/rage9/src/schema/catalog.rs` | `Catalog`: candidate texts per hash, their sources, the four states and the coverage arithmetic |
| `crates/rage9/src/psin/pso.rs` | `Field::auxiliary_kind`, so only a name-bearing word is collected |
| `crates/core/src/pso.rs`, `crates/core/src/odrp.rs` | the JSON and XML views: a candidate beside the hash, never in place of it |
| `apps/cli/src/metadata_names.rs` | `lforge debug names metadata` (`inventory`, `build`, `coverage`) |
| `apps/desktop/src/viewers/metadata` | the Metadata Viewer: hash plus candidate, ambiguity marked |

Nothing here replaces archive name resolution. `rpf::names` still owns entry
paths, its LUTs and its resolver; the metadata side reuses `StringTable` for
input, the shared access layer for opening archives, and adds a domain of its
own.

## Domains

`Domain` makes the separation explicit, and every hash is asked for in one
domain:

| Domain | Folds case | Width |
| ------ | ---------- | ----- |
| `MetadataIdentifier` | no | 32-bit |
| `ResourcePathHash64` | yes | 64-bit |
| `ResourcePathKey32` | yes | 32-bit |

A metadata name file declares `# domain: metadata32`, and both the name file
reader and the inventory reader refuse any other domain. An archive LUT is
therefore never read as a metadata table, and a stored inventory cannot have its
32-bit words resolved as though they were something else.

## The population

`inventory` examines **every row** of every archive it opens, whatever type the
row declares, and reads a 32-byte head to decide whether the payload is a
metadata format. A row stored behind the payload transform is read through the
provider stream the executable establishes, because refusing it would drop
resources the decoder can read.

The walk names each document by the format the decoder read, not by the magic
in its head, so a `PMAP` row is counted as `pmap`.

`--types` narrows the walk only when the caller asks.

## The inventory file

`names metadata inventory` writes JSON, schema
`leonida-forge.metadata-identifiers/1`:

```json
{
  "schema": "leonida-forge.metadata-identifiers/1",
  "domain": "metadata32",
  "documents": 18341,
  "resources": 19803,
  "occurrences": 939695,
  "distinct": 65235,
  "generatedStructures": 34011,
  "generatedRange": { "low": "0x00000100", "high": "0x00000120" },
  "lowestIdentifier": "0x00013DFA",
  "categories": { "field": { "distinct": 32030, "occurrences": 416880 } },
  "walk": {
    "rows": 23075,
    "signatures": { "0drp": 15768, "pmap": 56, "pso": 2517, "rbf0": 1462 },
    "decoded": { "0drp": 15768, "pmap": 56, "pso": 2517, "rbf0": 1462 },
    "notMetadata": 3272,
    "undecodable": 0,
    "skipped": {},
    "truncated": false
  },
  "resourceList": [ { "archive": "data.rpf", "row": 41, "format": "pso" } ],
  "identifiers": [
    { "hash": "0x0C928991", "occurrences": 12, "categories": { "field": 12 },
      "owners": ["0xA89B70F0"], "resources": [17] }
  ]
}
```

Only the positions the decoder establishes are collected. `owners` and
`resources` are bounded per identifier and exist to say where a hash is used.
Reloading the file restores them, so a stored inventory reports and filters
exactly like the run that wrote it.

## The name file

`names metadata build` writes a canonical text file, schema
`leonida-forge-schema-names: 1`:

```text
# leonida-forge-schema-names: 1
# domain: metadata32
0x0C928991	Tuning	dictionary
0x0C928991	tuning	0drp-text
0x6098A50E	Key	adjudicated	the value table orders it first
```

`HASH<TAB>NAME<TAB>SOURCE` with an optional basis. Records are sorted by hash,
then name, then source in `Source::ALL` order; exact duplicates are dropped and
different names for one hash are kept. An `adjudicated` record must state a
non-empty basis without control characters and must reproduce its hash, so it
cannot disagree with the corpus.

The same file is accepted by `--name-file` and by the desktop viewer, which both
read it through `core::access::load_name_tables` and recognise it by its
declaration. A plain name list is still an archive table.

## Sources

| Source | Offered by | What it selects from |
| ------ | ---------- | -------------------- |
| `dictionary` | `--dictionary` name tables | the table |
| `previous-generation` | `--previous-generation` name lists | the list, per file |
| `seeded` | `--seed` name files, whose adjudicated records and sources are carried over | the file |
| `executable` | `--exe`, initialized sections | the identifier shape |
| `rbf0` | `--root`, the names an `RBF0` payload defines | the walk |
| `rbf0-text` | `--root`, attribute, field and text-node values | the walk |
| `odrp-text` | `--root`, the text values a `0DRP` resource holds, including text pools | the walk |

A source runs only when `--sources` names it; `--sources` defaults to
`dictionary`. A path given for a source that was not selected is an error rather
than a silent no-op, and a selected source without the path it needs is an
error too.

A text that names nothing in the inventory is never stored. That is what keeps
the pass small: 8.4 million `0DRP` text values cost one pass and a few hundred
records.

A seed keeps the sources it states. Re-attributing its texts to `dictionary`
would credit one source with another's work.

### The executable source

The archive-path harvester cannot see a schema identifier. Its acceptance rule
requires a `.`, `/` or `\`, and it drops runs shorter than four bytes, so
`Position`, `Flags` and `CTuningFile` never reach it. The metadata source uses
the same scanners with a different shape: one word of ASCII letters, digits and
underscores, starting with a letter or `_`, two to 64 bytes.

A section contributes at
most 64 MiB and the whole source at most 256 MiB, so an executable cannot make
the build allocate a section's virtual size without a bound.

### Previous-generation identifiers

`--previous-generation FILE` accepts a name list and reports how many names each
file offered. Names are candidates: a matching hash makes one a preimage, not a
confirmed GTA VI identity.

No third-party dictionary is bundled. A list whose provenance and licence are
not established MUST NOT be imported.

## States

| State | Meaning |
| ----- | ------- |
| `unresolved` | no text reproduces the hash |
| `unique` | exactly one text does |
| `ambiguous` | more than one does; all are kept and none is chosen |
| `verified` | one candidate carries an adjudicated basis |

`verified` is not reachable from a hash match. Nothing in a decoded `PSIN` or
`0DRP` document stores the identifier text, so no scan can settle one; only an
entry that states why it is believed reaches that state. A verified hash that
also has a competing preimage reports the alternative count, and the JSON lists
every candidate.

`Coverage` counts the four states by distinct identifier and by occurrence, and
`Catalog::contributions` reports what each source added: identifiers it named
first, identifiers it corroborated with the same text, and alternatives it
added. `corroborated` means two sources offered the same text, not that the
identity is established.

How many texts a source offered is measured while it runs, so a `coverage` run
over a name file reports what each source claims there and omits that count
rather than saying a source offered nothing.

## CLI

```text
lforge debug names metadata inventory <root> --exe <exe> --output <file> \
    --recursive [--types 11,111] [--max-rows N]
lforge debug names metadata build --inventory <file> --output <file> \
    --dictionary <names.txt> --previous-generation <names.txt> \
    --exe <exe> --root <rpf> [--types ...] [--max-rows N] \
    --sources dictionary,previous-generation,executable,rbf0,rbf0-text,odrp-text
lforge debug names metadata coverage --inventory <file> --names <file> [--json]
lforge debug archive inspect <rpf> --row <n> --name-file <file> \
    --metadata-output <file> [--metadata-xml]
```

`inventory` and `build` are separate passes because the second filters against
the first. Both take the same `--types` and `--max-rows`: the inventory is what
the build is measured against, so the two must agree. `coverage` needs no scan,
so a source can be added, dropped or remeasured for the price of parsing a name
file.

Canonical resource paths are unchanged: `inventory` records a resource by the
archive label and the row, `inspect` still names a row by
`ResourcePath::display`, and no temporary spool path is ever recorded.

## Desktop

The Metadata Viewer shows the stored hash as the row label and the candidate
beside it:

| State | Label |
| ----- | ----- |
| unresolved | the hash alone |
| unique | `0xC0FFEE00  ·  Name` |
| ambiguous | `0xC0FFEE00  ·  ambiguous (2 candidates)` |
| verified | `0xC0FFEE00  ·  Name (verified)` |

An ambiguous row does not lead with one spelling: that would read as the answer.
The filter matches the label and the detail, so a candidate name finds its row
and the hashes still find it. Copying a row keeps the hash. The status bar
reports how many hashes were named, how many are ambiguous and how many are
verified. A document is never re-walked for
its candidates.

## Contract

`leonida-forge.psin-document/3` and `leonida-forge.odrp-document/3` state the
four name states, each candidate's sources, and the value representations: an
`opaque` value carries its stored width and the evidence for it, a bit set
carries every stored byte with its width, its lane and `bitsLow64` for the low
64 bits only, and a map link states whether its target record was decoded.
Version 2 used one identifier for two different map representations, nested entry
records and links; version 3 states the representation it actually serializes.
A consumer that reads version 2 must reject version 3 rather than read its map
entries as records: `schema` is the word to check, and the survey report names
the same contract in `storage`.
`leonida-forge.rbf0-document/1` is unchanged: an `RBF0` payload stores its own
names and none is replaced.

XML keeps the hash in the `name` attribute and adds `nameStatus`,
`resolvedName`, `nameSources` and, for a verified identity, `nameBasis` and
`nameAlternatives`. An ambiguous hash carries `nameStatus` and `nameCount` only:
XML has no array and a joined list could not be split again.

Neither contract changes the decode status. An unresolved schema name is a
naming fact; the document is still decoded. The status is the document's own
and one definition serves every view: `partial` when a block was not read, the
copied header disagrees or an issue was recorded. `data.rpf` row 41
(`0x006DD6C9.zmt`) is `partial` because two of its 83 blocks hold a type this
build does not decode.

JSON object key order is not part of the contract. `serde_json` sorts keys in a
CLI-only build and preserves insertion order when `preserve_order` arrives
through a dependency, so a consumer must read by name, not by position.

## Limitations

- No schema identifier has a verified text. The state exists and is tested; the
  population has no entry that qualifies.
- `previous-generation` rests on five identifiers. No licensed external list was
  available, so the source is a mechanism with a measured floor, not a survey.
- The walk enters a nested archive when a row declares the archive type, and
  reports a row it cannot read rather than guessing.
- Owners and resources are bounded to four per identifier; a hash used in more
  documents says so only by its occurrence count.
- Per-format coverage is derived from an identifier's recorded resources, so it
  is a lower bound for identifiers seen in more than four documents.
