# Discovery coverage inventory

What the discovery pipeline may reuse from `main`, and what it must still do
itself. Written for the fourth round, after the PSIN, LSCH, RBF0, 0DRP,
metadata-name and reference-resolution work landed.

Every claim below names a file and a line in this tree. When the code and this
file disagree, the code is right.

## 1. Reusable implementations

| Need | Reuse | Where |
| ---- | ----- | ----- |
| Open an archive and authenticate its metadata | `native::open_metadata_cancellable` | `apps/cli/src/discovery/walk.rs:300` |
| Row keys of a table of contents | `Metadata::name_hash`, `Metadata::name_key` | `crates/rage9/src/rpf/metadata/mod.rs:1225`, `:1231` |
| Payload decode, cancellable | `Entry::payload`, `Payload::read_cancellable` | `crates/rage9/src/rpf/metadata/entry.rs:191`, `payload.rs:523` |
| Classify a decoded payload and parse it | `core::metadata::decode_with_split` | `crates/core/src/metadata.rs:93` |
| Wider recogniser (RDS5, GFX, EDUP, ADAT, KB2, RPF9) | `core::inspect::recognise`, `inspect_with_names` | `crates/core/src/inspect.rs:255`, `:293` |
| Format-aware string extraction | `rpf::names::extract::detect`, `extract` | `crates/rage9/src/rpf/names/extract/mod.rs:175`, `:211` |
| Streaming binary string scan | `Scanner::new/push/finish/drain` | `crates/rage9/src/rpf/names/extract/mod.rs:265-300` |
| Candidate spellings and keys | `candidate_variants`, `hash_variant`, `path_like`, `relative_path` | `crates/rage9/src/rpf/names/harvest.rs:320`, `:385`, `:283`, `:313` |
| Hashing | `hash64`, `joaat`, `fold`, `identifier_hash` | `names/mod.rs:96`, `:130`, `:60`, `crates/rage9/src/schema/hash.rs:77` |
| Row index for matching | `HashIndex::insert_row`, `lookup` | `crates/rage9/src/rpf/names/index.rs:38`, `:60` |
| Reference text to row keys | `reference::variants`, `hashes`, `outcomes` | `crates/rage9/src/rpf/names/reference.rs:252`, `:380`, `:413` |
| Table key to names, with ambiguity | `Resolver::resolve` | `crates/rage9/src/rpf/names/resolve.rs:173` |
| LUT read, write, evidence | `Lut::read/parse/to_text`, `Evidence` | `crates/rage9/src/rpf/names/lut.rs:208`, `:222`, `:696`, `:78` |
| Metadata identifier population | `Inventory::collect` | `crates/rage9/src/schema/inventory.rs:288` |
| Metadata identifier to text | `Catalog::insert_in`, `lookup` | `crates/rage9/src/schema/catalog.rs:389`, `:460` |
| PE structure, sections, mapped ranges | `ExecutableView` | `crates/binary/src/pe.rs:215`, `sections` `:401`, `Mapped` `:120` |

## 2. Hash-bearing fields that are established

Width and namespace as the decoder establishes them. "Extracted now" says
whether the discovery pass records the field today.

| Format | Structure | Field | Width | Namespace | Evidence | Extracted now |
| ------ | --------- | ----- | ----- | --------- | -------- | ------------- |
| RPF9 | row, type 0 | name hash | 64 | `hash64` (folded) | RPF9-F107 | yes, stored |
| RPF9 | row, types 11, 14, 255 | key | 32 | `key32` (folded) | RPF9-F107 | yes, stored |
| RPF9 | row, any other type | both columns | 32 and 64 | by width | not established | yes, candidate |
| PSIN, 0DRP | `LSCH` structure record `+0x00` | structure name | 32 | `metadata32` | IDENT-D01, IDENT-D03 | no |
| PSIN, 0DRP | `LSCH` field record `+0x00`, not `0x100` | field name | 32 | `metadata32` | IDENT-D03 | no |
| PSIN, 0DRP | `LENM` enum record `+0x00` | enumeration name | 32 | `metadata32` | IDENT-D03 | no |
| PSIN, 0DRP | `LENM` value record `+0x08` | member name | 32 | `metadata32` | IDENT-D03 | no |
| PSIN, 0DRP | field auxiliary word, type `0x05` | structure reference | 32 | `metadata32` | IDENT-D03 | no |
| PSIN, 0DRP | field auxiliary word, types `0x60`, `0x62`, `0x65` | enumeration reference | 32 | `metadata32` | IDENT-D03 | no |
| PSIN, 0DRP | `Scalar::Hash32`, `PoolEntry::Hash32` | value hash | 32 | unestablished | IDENT-D04 | no, deliberately |
| PSIN, 0DRP | `Scalar::Hash64` | value hash | 64 | unestablished | IDENT-D04 | no, deliberately |
| RBF0 | none | - | - | - | text only | n/a |
| Texture dictionary | record `+0x18`, variant 6 at `+0x10` | record name | 32 | dictionary | `dictionary/mod.rs:193` | no |
| Drawable | parameter entry | `name_hash` | 32 | dictionary | `drawable/mod.rs:264` | no |
| Drawable | shader entry | `shader_hash` | 32 | parameter schema | `drawable/mod.rs:440` | no |
| Drawable | slot name record | `key` | 64 | `hash64` | `drawable/mod.rs:280` | no |
| Drawable | slot name record | `hash32` | 32 | dictionary | `drawable/mod.rs:283` | no |
| Drawable | header | own name | 32 | dictionary | `drawable/mod.rs:311` | no |
| Drawable dictionary | member | `hash` | 32 | `joaat` of the member name | `drawable_dictionary/mod.rs:136` | no |
| RDS5 | container | descriptor keys | 64 | texture keys | `rds5/mod.rs:727` | no |
| Skeleton | bone | `identifier` | 32 | own key map, algorithm unestablished | `skeleton/mod.rs:221` | no |

Fields the decoders read but do not establish as names, and which discovery
must not treat as hashes: the structure and enumeration `+0x04` words, `Hash32`
pool elements, type codes, counts, `Reference.word` and `TextValue.word`
(`(offset << 20) | block`, `crates/rage9/src/psin/pso.rs:28`), `RDS5`
`Entry::locator`, and `CipherDescriptor::key_id`.

## 3. Hashing implementations

| Function | Where | Rule |
| -------- | ----- | ---- |
| `fold` | `crates/rage9/src/rpf/names/mod.rs:60` | ASCII upper case to lower case, `\` to `/`, nothing else |
| `hash64` | `names/mod.rs:96` | MurmurHash3 x64-128 first word, seed 0, folded bytes, low length byte only |
| `joaat` | `names/mod.rs:130` | Jenkins one-at-a-time, folded bytes, stops at NUL |
| `identifier_hash` | `crates/rage9/src/schema/hash.rs:77` | case-sensitive Jenkins one-at-a-time, no folding |

`identifier_hash` and `joaat` are different functions over different domains.
`hash.rs:70` says so, and `hash.rs:104` tests it. A 32-bit word is never
reinterpreted across the two domains (IDENT-D02).

## 4. Canonical path rules

| Rule | Where |
| ---- | ----- |
| Hash input folds ASCII case and separators | `names/mod.rs:60` |
| Stem is the text before the last `.` | `harvest.rs:320`, `resolve.rs:353` |
| Leading `/` and `\` trimmed for candidates | `harvest.rs:337`, `reference.rs:252` |
| `$(name)` and `${name}` prefixes stripped, `name:` device stripped when it has two or more characters | `reference.rs:258-317` |
| Mount prefix must end in a separator, 253 bytes at most | `metadata.rs:114`, `names/mod.rs:56` |
| Rejected path shapes: empty, `.`, `..`, absolute, `: < > " \| ? *` | `names/mod.rs:152` |
| Name table entries are UTF-8, 4096 bytes at most, no control characters, no bidi overrides | `table.rs:241` |
| Reported paths are relative to the root with `/` separators | `names.rs:705`, `verify.rs:332`, `census.rs:516`, `metadata_names.rs:344` |

The first and last rules are the whole of the path model. Discovery must not
add its own.

## 5. Reference resolution

Two resolvers exist and both are integrated.

The archive resolver answers "which rows do these names map to". A table entry
is either a bare candidate path or `hash64:HEX<TAB>name` (`table.rs:200`). A
candidate path goes through `Types::resolve` to a `(Key, type_id)` pair, and
the key indexes the rows of that type. A declared mapping indexes its own key
directly. `Resolver::resolve` reports each row as unresolved, resolved or
ambiguous (`resolve.rs:65`), and a name counts as verified when hashing either
the whole text or its stem reproduces the key (`resolve.rs:353`). Table order
is the local file first, then the built-in LUTs (`crates/core/src/access.rs:287`).

The metadata resolver answers "which text is this 32-bit identifier". A
candidate text is stored only when `identifier_hash` reproduces a hash the
inventory holds (`catalog.rs:389`), and up to 32 candidates per hash are kept
(`catalog.rs:45`). A candidate carries a status: verified, unverified or
unresolved (`catalog.rs:142`).

Reference text resolution sits above both. `debug names explain` and
`debug names references` turn a request path into variants, hash each variant
with both path algorithms, and look the keys up in a row index
(`apps/cli/src/references.rs:64`, `:248`). Rows that match are corroborated
when the row also stores the other width of the same text
(`references.rs:450`).

## 6. Executable harvesting

`ExecutableView` parses the PE header and section table by hand
(`crates/binary/src/pe.rs:337`). No PE dependency is used. It exposes sections
(`:401`), `classify_rva` (`:429`), `rva_to_file_offset` (`:443`), `file_len`
(`:416`) and `sha256` (`:487`).

Two harvester exist, both with the same shape. `names::Harvester::executable`
(`apps/cli/src/names.rs:974`) and `metadata_names::harvest_executable`
(`apps/cli/src/metadata_names.rs:1127`) open the executable, walk sections
whose characteristics say initialised and readable, skip `.reloc`, `.pdata`,
`.debug`, `.tls`, `.bss`, `.gfids` and `.00cfg` (`names.rs:1270`), and run the
string extractor over the rest with a 64 MiB per-section cap.

Neither walks the whole file. Neither reads overlay data or the bytes between
the end of the section table and the first section. No code enumerates the file
ranges no section covers, so a discovery pass that claims whole-file coverage
has to compute them itself from `Section::raw_range`.

There is no loose-file walker anywhere. `native::collect_archives`
(`crates/core/src/access.rs:746`) finds `.rpf` only; `discovery::walk::discover_roots`
(`apps/cli/src/discovery/walk.rs:882`) is a copy that also accepts `.zip`.
Every other non-archive input is an explicit command-line path.

## 7. Duplicated and obsolete code

| Duplicate | Instances | What to do |
| --------- | --------- | ---------- |
| Archive directory walk | `core/src/access.rs:746`, `discovery/walk.rs:882` | Extend the shared one with an extension set and delete the copy |
| Relative path formatting | `names.rs:705`, `verify.rs:332`, `census.rs:516`, `metadata_names.rs:344` | Keep one helper |
| Row column extraction | `names.rs:712`, `references.rs:693` | Use `Metadata::name_hash` and `name_key` |
| Archive to index to match | `names.rs:446-1235` | `discovery` already covers it through the state file |

The old `names harvest` command builds a `HashIndex` in memory, matches
candidates against it, and writes JSONL. `discovery` does the same thing
through SQLite, with resume and evidence. Two implementations of one idea is
one too many, but `harvest` is a documented command with its own JSONL schema,
so removing it is a separate decision and not part of this round.

## 8. Gaps this round has to close

1. Structured hash extraction. No code reads the metadata identifier positions
   of section 2 out of a decoded document into the analysis state. `Inventory`
   records them but nothing stores them as discovered hashes with provenance.
2. Payload-level structures. Nothing runs the texture dictionary, drawable or
   drawable dictionary parsers during a scan, so their fields never reach the
   state.
3. Mixed-domain matching. `names` handles the two path classes, `metadata_names`
   handles `metadata32`, and nothing matches across all three.
4. Executable coverage. Sections only, no overlay, no file gaps, and ASCII
   only in practice.
5. Loose files. No walker, no content-based classification, no scan.
6. Report defects. Active time double counts, because each archive adds its own
   elapsed time (`discovery/walk.rs:260`, `:274`, `:281`) and the invocation
   adds the whole run again (`discovery/mod.rs:428`). `status` reads counters
   without one transaction, and a failed scan used to write two JSON documents
   to stdout.
