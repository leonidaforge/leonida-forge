# Archive string and hash discovery: fourth round

Rebase onto the integrated work, then the extraction and coverage changes that
followed from it. Written 2026-11-29.

Historical record. The branch state below describes the time of writing, not the current tree.

## Repository status

| Repository | Worktree | Branch | Base | Head | State |
| ---------- | -------- | ------ | ---- | ---- | ----- |
| `leonida-forge` | `worktrees/archive-string-hash-discovery/leonida-forge` | `feat/archive-string-hash-discovery` | `main` `8cbb9e3` | `9e4821f` | clean, 25 commits ahead, no merge commit |
| `research` | `worktrees/archive-string-hash-discovery/research` | `feat/archive-string-hash-discovery` | `main` `efb958f` | `e989954` | clean, 5 commits ahead |

Neither branch is merged or pushed. `main` is untouched.

The analysis binary is `C:\research\build\asd-r5\release\lforge.exe`, built from
`9e4821f` with `CARGO_TARGET_DIR=C:\research\build\asd-r5`.

## What the rebase had to fix

Four conflicts, all resolved by keeping `main`'s design and adding discovery to
it. The follow-up work the rebase exposed:

- `Input::Payload` held a 224-byte payload beside an 8-byte file handle.
- Every discovery failure exited 1. A scan that covered the installation but
  could not read some entries is partial completion, so it now exits 3.
- A failed `--json` scan wrote its summary and then a second error document, so
  stdout was two JSON values. One document per invocation now, enforced by a
  `Failure` that records whether the command already reported.
- The help-column test compared padding, which a new subcommand moves.

## Reuse instead of a second implementation

`docs/internal-discovery-coverage.md` lists every reusable piece with file and
line. The ones this round actually calls:

- `lforge_core::metadata::decode_with_split` and
  `lforge_rage9::schema::inventory::Inventory::collect` for decoded documents.
- `lforge_binary::pe::ExecutableView` for the executable.
- `native::open_metadata_cancellable`, `native::contents_state`,
  `native::transformed_payload` for archive access and payload decoding.
- `rpf::names::extract` for strings, `candidate_variants` and `hash_variant`
  for the two path classes, `identifier_hash` for metadata identifiers.
- `Lut` for export.

No format is parsed twice and no hash function is reimplemented.

## Extraction

A source is classified by content. The archive readers answer first, then the
PE reader, and anything else is scanned as a file, so an extension decides
nothing and no regular file is dropped from the inventory.

A PE image is scanned as one entry per file-backed region: the headers, each
section's raw data, the gap between consecutive sections, and the overlay past
the last section. Virtual space with no file content is never read.

Binary payloads are scanned for UTF-16LE and UTF-16BE as well as UTF-8, each
pass with its own partial state, so a wide string that straddles a read
boundary is assembled rather than split.

A payload a decoder recognises has the identifier positions
`formats/metadata/identifiers.md` establishes read out of the parsed document
through `Inventory::collect`. They are stored in a new `metadata32` namespace
and matched against every text with `identifier_hash`, case-sensitive and
without folding. Those identifiers never enter a LUT file: a LUT holds the two
archive path namespaces, and a 32-bit metadata word is not a path key.

## Reporting

- Active time was counted twice: each archive added its own elapsed time and
  the invocation added the whole run again. One measurement per invocation now,
  recorded after each source so an interval is added once and a killed run
  still reports the time it worked.
- Root status was written only at the end of an invocation, so a killed run
  left every root `pending`. Each root now carries the outcome of its own scan
  as soon as it has one.
- `status` reads every counter inside one transaction, so a commit from a live
  writer cannot make two counters disagree.
- One inventory row per root file, written before anything is scanned, so a
  file that is not reached yet is present with its kind and identity.
- The rejected-sequence counter mixed two decisions. A run shorter than the
  minimum length was never a candidate: that count is now `excluded_short`,
  stored per run. `rejected` counts sequences at least the minimum length that
  failed the shape rule, stored per entry. On the 120 MB executable the two
  add up to exactly the old total: 28,473,941 and 16,635,311.

## Decoding

`contents_state` reports `validated` when a payload opens and its chunk table
holds but no chunk has been decoded. The scan matched only `stored` and
`decoded`, so every such row was recorded as failed with the reason "the
payload cannot be read". `script.rpf` was 1013 failures of that kind and now
scans complete with none, including `script.rpf!/row:0!/row:0`, the row two
earlier rounds reported as undecodable. The row was readable; the discovery
classification was wrong. An unrecognised state now reports its own name.

## Measurements

| Input | Command | Decoded | Throughput |
| ----- | ------- | ------- | ---------- |
| `bench/payloads`, 12 payloads, fresh state | `debug discovery bench` | 7.4 MB | 13.1 MiB/s |
| the same, populated state | `debug discovery bench` | 7.4 MB | 14.4 MiB/s |
| `game_scarlett_master.exe` | `debug discovery scan` | 120.2 MB | 11.3 MiB/s |
| `script.rpf` | `debug discovery scan` | 7.1 MiB | complete, 0 failures |
| `data.rpf`, one job | `debug discovery scan --jobs 1` | 1396 MiB | 117.8 s |
| `data.rpf`, eight jobs | `debug discovery scan --jobs 8` | 1396 MiB | 55.1 s |

`data.rpf` is 42 archives and 23075 entries. The eight-job run decodes 25.3
MiB/s, and both runs report the same findings: 504890 strings, 16253 hashes,
5907 named keys, 5239 name records, 2168 string records and 8373 match records.

Where the time went on that archive, before and after the three changes below,
as the scan reported it:

| Stage | Before | After |
| ----- | ------ | ----- |
| Narrow scan | 30.3 s | 15.7 s |
| Wide (UTF-16) passes | 104.4 s | 61.3 s of thread time |
| State write | 53.3 s | 15.2 s |
| Read and reconcile | 54.2 s | 33.4 s |
| Wall | 189.8 s | 55.1 s |

Three costs were removed, and each is measured rather than argued. The scanner
built a string for every byte run and allocated again inside the name check,
when a binary payload yields about 357 million runs and keeps 500 thousand. The
match compared every hashed variant with every stored key in one SQL join, so
millions of variants had to be written and indexed first; the keys fit in
memory, and a variant that addresses nothing is no longer stored. And the rows
of one archive ran on one core, because the scan wrote to the state as it read.

Gateing the wide passes per chunk instead of latching them per payload was
tried and reverted: it scans fewer bytes, measured no faster, and it moved the
run counters, which are evidence.

Installation inventory: 109 files, 208.6 GiB, of which 22 RPF9 archives, 18 PE
images and 69 other files. This matches the historical inventory.

## The complete installation run

One pass over `D:\GTA VI` finished in 8 h 18 min and exited `3`
(`complete_with_failures`). It decoded 318 GiB and read 4425 archives, 4316 of
them nested, covering 1 109 548 entries. Seventy-six entries could not be read:
72 are past the 512 MiB payload limit and 4 fail in the payload transform at
row 0.

| Result | Count |
| ------ | ----- |
| Unique keys | 1 118 004 (911 451 `hash64`, 206 553 `key32`) |
| Keys with a name after the export | 350 267 (31.3%) |
| Distinct strings seen | 41 744 632 |
| Match records | 557 652 |
| Metadata identifiers | 87 025, of which 4 322 matched |

Where the 29 875 s went: extraction 3 973 s, wide passes 8 129 s, writes
15 504 s, and the closing sweep about 3 h. The write is the largest single cost
at 52% of the run, and the sweep is the second: both are state work rather than
reading.

## Importing names that this installation did not produce

`debug discovery import` takes one JSON object per line — `text`, `namespace`
(`hash64`, `key32` or `metadata32`) and `hash` — and adds **only the text** as a
candidate. The value a record asserts is never inserted as a key. A LUT is
supposed to describe what is in this installation, so a key it never stored
must not appear in it; the matching may confirm that an imported name addresses
a key the run already holds, and nothing more. A record is attributed to a
namespace only when `hash64`, `joaat` or the metadata identifier reproduces its
value from the name, and the counts report the three cases apart: `consistent`,
`observed_keys` and `unheld_keys`.

511 078 records from two outside tables were imported, covering 310 005 distinct
names. Every one of them carries a 32-bit key record, and 201 073 also carry a
metadata identifier for the same name. The import added 306 863 candidates,
found that 7 245 records address a value this run stored and that 503 833 do
not, and wrote 8 022 match records.

The yield is small and the reason is structural. Both tables are 32-bit joaat
values, so they can only ever address the 206 553 `key32` keys; the 911 451
`hash64` keys were out of reach before the first record was read, and no source
had 64-bit hashes. The names are also from an earlier title, so most simply do
not occur here.

| LUT | Keys | With text | Name records | String records | Unnamed |
| --- | ---- | --------- | ------------ | -------------- | ------- |
| `hash64` before | 911 451 | 259 517 | 171 144 | 135 037 | 651 934 |
| `hash64` after | 911 451 | 259 553 | 171 144 | 135 544 | 651 898 |
| `key32` before | 206 553 | 90 750 | 8 033 | 87 435 | 115 803 |
| `key32` after | 206 553 | 90 788 | 8 033 | 87 691 | 115 765 |

No key was added and no key was lost. Seventy-four keys gained text, all as
string records, and no new filename record was produced. The largest gain is in
the namespace that reaches no LUT at all: matched metadata identifiers went from
4 322 to 10 844.

## What opening the state costs

Matching needs every key the run holds in memory, and reading it was the most
expensive thing these commands did.

- `KeyIndex::load` reads the whole occurrence table, 63 000 831 rows. `row_type`
is in no index, so SQLite fetches one table row per index entry: 243 GB read and
59 million read operations on a 17.6 GB file, measured for the import, which
then spent 4 234 s in total.
- Commands that never match paid the same cost. Export, status and failures
opened the state, built the index and then queried the tables directly. A killed
export had spent 185.7 s and written nothing. The index is now read only when
the store is opened for writing, and matching refuses to run if it was not read,
so the mistake fails instead of reporting that nothing resolves. Export went
from 411 s to 44.2 s on the same state.
- `stats()` runs about 25 aggregates over that same 63 million rows, several of
them `SELECT DISTINCT ... FROM hash` or `NOT IN (SELECT ...)` with a
`HAVING COUNT(DISTINCT ...)`. Over one import invocation the whole process read
1.15 TB and 280 million read operations.

Reading the index sequentially instead of by index order, and replacing the
per-text lookup that the import uses with a single join, are both still open.

## The LUT holds names, not keys

Version 5 is `hash<TAB>text` and nothing else. It exists because version 4 mixed
a proof with an inference and gave a reader no way to tell them apart. A `key32`
record whose text was `occ_regions_5_2.#mt` sat at `0x000C6F4E`, which is
`joaat("occ_regions_5_2")` and not `joaat` of the text. The record was sound by
the engine's stem rule and false to anyone who hashed the text, and nothing in
the file said which rule applied. On that LUT the split was 203 377 records
proved by the text and 143 817 proved only by its stem.

So the format now holds one kind of record: the text reproduces the key as
written. The writer refuses anything else, and `debug names audit` checks the
same single rule instead of the text-or-stem pair it accepted before, so the two
cannot disagree. Placeholders, the record kind and the evidence field went with
it; the key inventory stays in the state, where `debug discovery status` reports
it.

The audit had to be taught the new shape rather than only the new rule. Version 4
kept filename-safe names and general text in separate lists, and the audit walked
the first, so on a version 5 table it was walking an empty list: `path_unsafe`,
`extensions`, `named_keys` and the verified counts all read zero because nothing
had been looked at, and `ok` passed on `0 == 0`. It now runs one set of checks
over both record shapes, reports its counts rather than the length of a truncated
example list, and passes only when no record contradicts its key. The difference
is not academic: on the exported `key32` table the honest audit finds 126 texts
that are not safe paths and 17 normalized duplicates, where the previous one
reported zero of each.

Those 126 are collision artefacts, not errors. A 32-bit `joaat` has collisions,
and a garbage string that happens to hash to a real key reproduces it as truly as
a name does; the `key32` table writes 200 110 texts over 198 289 keys for that
reason. They are harmless as data and misleading as names, and a consumer that
applies them as names must check the path — the Explorer does, through
`relative_path`, and the command line does not.

The export had the same defect in its own counters: `invalid_filenames` and
`unsafe_texts` were literal zeros, so a report could not say that a record was
dropped or that a written text is no name. Both are measured now, and the export
prints `0 invalid filenames, 126 unsafe texts, 733 unused variants` for the
`key32` table, which is the same 126 the audit finds by reading the file back.

The extension is not lost, because the engine never hashed it. A reader recovers
it from the entry type, and the engine answers that question itself: its loader
keeps a table of extension strings indexed by type id, in three rows of
spellings, and the path resolver reads the first. That table is the one the
reader uses, so a name it resolves and a name the engine's own accessor resolves
cannot disagree.

Measurement was tried first and lost. Names found in the wild disagree with the
engine about several types — type 15 was seen carrying 127 116 names ending
`zdr` and 103 252 ending `zbdr`, while the engine declares `zbdr`; types 99 and
114 were off by the same kind of margin — and the reason is that a name in the
wild records what a contributor wrote, not what the loader expects. The `#`
spelling that dominated the corpus is real, but it is the engine's third row, the
hash spelling, not the path one. Where the two disagree the reader follows the
loader.

So a registered type settles the extension from its id alone and the payload is
never consulted, and the id the loader answers "no extension" for is the only one
whose payload is read, to name what it holds. An unregistered id gets nothing.

An extension completes a name only when the row's key establishes that name. A
candidate that does not reproduce its key is untested text, and dressing it as a
file name would claim more than is known.

| | version 4 | version 5 |
| --- | --- | --- |
| `hash64` records | 1 640 545 | 882 520 |
| `key32` records | 347 194 | 200 110 |
| `hash64` size | 107 MB | 42.2 MiB |
| `key32` size | 25.6 MB | 11.4 MiB |
| export | 1 252 s | 44.5 s |

Export also stopped collecting the key set first, which was a pass over
63 000 831 occurrence rows to list keys the file no longer carries. Of the
1 082 630 records written, an independent implementation of both hashes
confirmed that every one reproduces its key.

## The collection the application ships

The tables above were published in the research repository, next to a small
declared seed in `crates/rage9/data` that the application actually loaded. That
put the names where nothing read them and left the seed where everything read it.
A table of names is application data, so the collection moved into the
application and replaced the seed.

Three things had to change for the collection to be complete.

**A key with no name keeps its row.** Version 5 records were written only where a
text reproduced the key, so 28 931 `hash64` keys, 8 264 `key32` keys and 46 297
`metadata32` keys — keys the installation stores and no discovered text explains
— existed only in the state database. They are now written with an empty text
column, and the tab stays. The reader treats such a line as an unnamed key,
which is the record version 2 already had, so no new version was needed. Ordinary
name resolution skips them; export, merge and import read them, which is the
point: a name imported later lands on a key the installation already had,
without another scan.

**Files are named after the hash function.** `rpf9-hash64.lut` and
`rpf9-key32.lut` named an archive format and left the third namespace out
entirely. The three namespaces use three functions, and the function is what
decides whether a text reproduces a key:

| file | namespace | algorithm | width |
| --- | --- | --- | --- |
| `murmur3-x64-128.lut` | `hash64` | MurmurHash3 x64-128, first word | 64 |
| `joaat.lut` | `key32` | Jenkins one-at-a-time over folded bytes | 32 |
| `joaat-case-sensitive.lut` | `metadata32` | Jenkins one-at-a-time over the bytes as written | 32 |

`key32` and `metadata32` are not consolidated, although both are Jenkins
one-at-a-time. The path hash folds ASCII case and `\`; a document identifier does
not. One file cannot be validated by one function if its records were produced by
two, and the whole point of version 5 is that a reader can check every line
without knowing where it came from.

**The complete collection is what is embedded.** `Builtin` reads all three files
from `crates/rage9/data`, and a file of the same name beside the executable is
still merged after them. The name table holds every namespace at once, so its
entry cap had to rise from 2^20 to 4 * 2^20.

The cost of loading everything by default is real and is not paid down here:
parsing the three tables takes about 3.1 s per process, and the release binary
grew to 127 MB. Both are straightforward to address — an index next to the data,
or a lazier merge — and both belong with the performance work this task defers.

## A record states what its text is for

Version 6 is `hash<TAB>text<TAB>use`. The third column is not confidence and not
evidence: it says what the text does, and a reader asks for the use its context
needs. The supported uses are `filename`, `identifier` and `text`; a record whose
function is not established states `unknown`, and nothing is added beside it.

| use | the text is |
| --- | --- |
| `filename` | a file name or resource path, relative and safe to open |
| `identifier` | the name of a structure, element, attribute, property, field, enum or member |
| `text` | a string stored as a value inside a structure |
| `unknown` | none of these is established |

A text may serve more than one purpose. The uses are then comma-separated in the
fixed order `filename`, `identifier`, `text`, so two writers that agree on the set
agree on the bytes. A key nothing names leaves both trailing columns empty, since
a key with no text has no use either.

The column exists because the same table served two jobs and the reader could not
tell them apart. A row's name resolution wants a file name; a metadata field
wants an identifier; a text viewer wants the strings. Before version 6 every
record looked alike, so a consumer that applied the table as names applied
everything in it: the `key32` table's 126 unsafe texts were only the visible
part, and a dialogue line that happens to reproduce a row's key would have been
offered as that row's file name.

Classification is functional, not provenance. The state records what a text was
extracted from and whether the run looked like a path, not who contributed it, so
the export decides from three facts it has: the namespace, whether the run was
path-shaped, and whether the text is a relative path this reader can open.

- A document identifier is one by construction: the hash was taken from a position
  the document declares as a name. Every `metadata32` record states `identifier`.
- A path-shaped text that is a relative path states `filename`.
- A path-shaped text that is not a relative path states `unknown`. Something
  addresses the key, but it is not a name.
- Everything else states `text`.

A bare word stays `text` even though it could be spelled as a file name, because
shape alone does not establish that a row is named by it. The cost is that a
root-level extension-less name is not offered as one; the alternative is offering
a value as a path.

Lookup takes the filename context. `Resolver` considers a record only when it
includes `filename`; a record that states `unknown` is tried in a second pass,
for rows nothing else named. So a version 5 table — every record of which reads
as `unknown` — still resolves names, and it can never displace a name the newer
table knows is a file name. A stored value stays in the table for the context
that wants it, and never competes for a row's name.

| file | keys | records | `filename` | `identifier` | `text` | `unknown` | unresolved |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `murmur3-x64-128.lut` | 911 451 | 882 520 | 744 726 | 0 | 860 830 | 0 | 28 931 |
| `joaat.lut` | 206 553 | 200 104 | 36 369 | 0 | 163 615 | 120 | 8 264 |
| `joaat-case-sensitive.lut` | 87 025 | 41 164 | 0 | 41 164 | 0 | 0 | 46 299 |
| total | 1 205 029 | 1 123 788 | 781 095 | 41 164 | 1 024 445 | 120 | 83 494 |

The counts of the last four columns are per record and can exceed the record
count, because one text may serve several purposes. 723 036 records state both
`filename` and `text`, and all of them are in the `hash64` table: the same key is
addressed both by the bare text `s01_w16_055_hd` and by the typed path
`s01_w16_055_hd.#dr`, whose stem is that text. One row states both uses rather
than two rows arguing over the same key.

Every key of the previous collection survives, and no text was added. Eight
records went: the imported records that concatenated two spellings with ` | `.
Neither alternative of any of them reproduces the key it was filed under, so
none was ever a name; six of the keys are still named by another text, and two
now carry no text at all.

The `joaat.lut` figure of 120 `unknown` records is the collision set the version
5 audit called unsafe paths: `pack:/nail_2_9_nail_02.clip` and 119 like it. A
32-bit `joaat` collides, and a string that happens to reproduce a key states a
fact about that key while being no name for it. The audit now separates the two:
`path_unsafe` counts records that claim to be a file name and are not one, and
fails the table; `unusable_names` counts records that claim nothing and cannot be
a name, and reports them.

Three counters keep the checks honest. `contradictions` counts keys the file
calls both named and unresolved — a key is one or the other, and the reader drops
the unresolved line, so a file that states both is reported rather than silently
repaired. `rejected` counts texts the writer was given and did not write, because
they do not reproduce their key or cannot fit a record line, so no export can
lose a record without saying so. And the version declaration is now compared with
the one already read: two different versions in one file were accepted before,
and the rewrite that followed dropped every record the losing version had
contributed.

## Tests

`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
warnings` and `cargo test --workspace` pass. New coverage:

- Metadata identifier extraction: structure, field, enumeration and member
  positions are stored; a word that names an undefined structure is not.
- A metadata identifier matches its own text and does not match a folded
  spelling, and never produces a LUT record.
- An executable is read over every stored byte: a string in a section and a
  UTF-16LE string in the overlay both match archive hashes.
- A loose file is scanned and its strings match archive hashes.
- A file that is no archive and a zip entry that is no archive are scanned, not
  dropped.
- A partial scan writes exactly one JSON document.

## Not done

- An independent review pass over the whole diff. Lint, tests and the analyses
  above were run, but a separate reviewer did not.
- A low-disk-space stop. Disk use is monitored by hand, not by the scan.
- Payload-level structures: the texture dictionary, drawable and drawable
  dictionary parsers are not yet run during a scan, so their name hashes are
  still absent from a run.
- Type 14 and type 111: no new evidence this round.
- Within one key, records are ordered by form and then by text, so a short
  colliding string sorts ahead of the longer real name. On `key32` that leaves
  1844 keys carrying several texts where a first-record consumer would take the
  wrong one; the LUT keeps every text as its own record, so no evidence is lost.
- Reading the key index and `stats()` are still the two largest costs of a write
  command, and neither has been attacked yet.

## Two-phase pipeline

One pass over the installation interleaves hash discovery with string scanning,
which ties the two costs together. Two of the three costs that made that
interleaving expensive are gone: the match no longer stores a row per hashed
variant, and the scan no longer needs the connection while it reads. The base
map is still written by the same pass that reads the strings, so one archive is
the unit of work and a worker is a row.

`--jobs N` reads N rows of one archive at the same time. A row is scanned on a
worker when nothing about it needs the state, and comes back to the writer when
its payload is itself an archive, is stored behind the payload transform, is
malformed or is past a limit, so the hard cases keep one implementation. Eight
jobs is this machine's plateau: the writer, at 15.2 s of a 55.1 s run, is the
serial floor.

`--hashes-only` still collects the base map and nothing else, and is what a
later phase would read instead of rescanning.

Known gaps: a payload is decoded twice, once to classify and once to scan, and
a binary payload is still scanned three times, for UTF-8, UTF-16LE and
UTF-16BE. The wide passes are half the remaining scan cost.

## Where the command lives

The whole tree is under `debug`, not at the top level: an installation-wide
scan is research tooling, not part of the public archive interface.

## Operating the run

```powershell
# start or resume (add --new-run to start over)
& C:\research\build\asd-r5\release\lforge.exe debug discovery scan "D:\GTA VI" `
  --executable "D:\GTA VI\game_scarlett_master.exe" `
  --state C:\research\archive-string-hash-discovery\state\installation.sqlite `
  --temp C:\research\archive-string-hash-discovery\temp `
  --jobs 8 `
  --lut C:\research\archive-string-hash-discovery\output\run `
  --baseline C:\research\archive-string-hash-discovery\baseline-c24095f `
  --overwrite --json

# progress, failures, retry, final reconciliation, export
& ... debug discovery status    --state ...\installation.sqlite --json
& ... debug discovery failures  --state ...\installation.sqlite --limit 0 --json
& ... debug discovery retry     --state ...\installation.sqlite
& ... debug discovery reconcile --state ...\installation.sqlite --json
& ... debug discovery export --state ...\installation.sqlite `
    --output ...\output\merged --merge ...\baseline-c24095f --overwrite --json
```

The detached launcher is `reports/run-installation.ps1` under the analysis
workspace. It starts the scan as its own process, refuses when a scan is
already running against the same state (naming its process id), writes the
log pair named after the state file, and takes `-Foreground` to run in the
console instead. A console event aimed at the terminal a scan shares would
otherwise kill it mid-write. An earlier VBScript launcher was dropped: it
failed silently on a reserved identifier, which is exactly what a launcher
must not do.

Verified: the guard reports the live process, and a start against a throwaway
state writes one valid JSON document and exits `complete`.

Three pieces, and each exists for a reason a failure taught:

| Piece | Role |
| ----- | ---- |
| `reports\run-installation.ps1` | builds the command, refuses a duplicate writer, prints the exact command line before running it |
| `reports\run-installation.cmd` | runs the script with both streams captured, so the scheduler's task is the scan rather than its orphaned parent |
| scheduled task `lforge-discovery` | owns the process, so terminal cleanup cannot reach it |

Two launcher defects cost a run each, and both are worth remembering.

- A scan started under the terminal that launched it dies when that terminal
  is cleaned up, with no message and no summary. Hence the scheduled task.
- Hand-quoting the arguments broke the baseline. PowerShell keeps a written
  quote pair on a token that contains a space and re-escapes it on one that
  does not, so `"C:\...\baseline-c24095f"` reached the binary with the quote
  characters in the value and the baseline was rejected as "not a directory
  holding the name tables". Arguments are passed as plain values now, and
  PowerShell quotes the native command line itself.

The script prints the command line before running it, so this class of defect
is one look at the log away instead of invisible.
