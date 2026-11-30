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

Stage times for the fresh bench run: extract 0.152 s, persist 0.249 s, flush
0.024 s, reconcile 0.015 s, total 0.560 s. Persistence is the largest stage.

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
which ties the two costs together. The pipeline is being split instead.

Phase 1 collects the base map and nothing else: every row key, and the
identifier positions of each decoded document. `--hashes-only` does that. It
skips string extraction, so the bytes of a payload no decoder recognises are
never scanned, and it skips the matching pass including its per-archive joins.

Phase 2 probes that map. Each worker loads it into memory, scans one source,
hashes each candidate and asks whether the value is present. A miss costs one
hash and no database write, which removes the thirteen `candidate_key` rows per
string and the watermark joins that dominate the single-pass run.

Known gaps to close inside phase 2: a payload is currently decoded twice, once
to classify and once to scan, and binary payloads are scanned three times for
UTF-8, UTF-16LE and UTF-16BE. Parallelism multiplies both, so they should be
fixed before the worker count is raised.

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
