# Archive string and hash discovery: fourth round

Rebase onto the integrated work, then the extraction and coverage changes that
followed from it. Written 2026-11-29.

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
- The complete installation run was started and is still going. Final
  reconciliation, merged LUT export, audit and the coverage reports depend on it
  finishing.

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
  holding rpf9-*.lut files". Arguments are passed as plain values now, and
  PowerShell quotes the native command line itself.

The script prints the command line before running it, so this class of defect
is one look at the log away instead of invisible.
