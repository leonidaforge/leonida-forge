# Archive string and hash discovery: handoff

Third round: correctness of the baseline and of the evidence model, the
performance fix, and the execution. Written 2026-11-27.

Historical record. The branch state below describes the time of writing, not the current tree.

## Repository status

- `leonida-forge` worktree `worktrees/archive-string-hash-discovery/leonida-forge`,
  branch `feat/archive-string-hash-discovery`, head `d5c9a8c` before the last
  test commit; the working tree is clean after each commit.
- `research` worktree `worktrees/archive-string-hash-discovery/research`, branch
  `feat/archive-string-hash-discovery`, head `bc97042`.
- Neither branch is merged or pushed. `main` is untouched.
- The analysis binary was built with `CARGO_TARGET_DIR=F:\research\build\asd`
  from the committed revision at the time, SHA-256 `4EBEF91F...`. The shared
  `leonida-forge/target` directory is used by every worktree and is not a
  trustworthy identity for a run; the second run used it, which is why this
  build is isolated.

## Evidence integrity

- Canonical baseline: the published name tables in `research/names` at research
  commit `c24095f`, 2250 and 233 records,
  SHA-256 `B7092C20...` and `59AD8DE1...`. A snapshot with those digests is at
  `F:\research\archive-string-hash-discovery\baseline-c24095f`. Those files are
  no longer stored in the research repository; the collection lives with the
  application, under `crates/rage9/data`.
- The second run used `analysis/lut-merged` as its baseline. That file came from
  the first pipeline, which recorded both row columns as keys for every type; it
  holds 4999 `hash64` and 2865 `key32` keys, most of which were never published.
  Loading it would have re-imported keys the corrected rules do not establish.
  It is not used, and no state file was migrated from it: the contaminated keys
  cannot be separated from the legitimate ones without re-deriving them, so the
  new run starts from an empty state and the canonical LUT only.
- A key now carries its evidence: `stored` (a field whose class the archive
  establishes), `literal` (a hexadecimal literal or a number under a hash field
  name), `candidate` (a column whose class is not established), `baseline`
  (from a previous LUT). The state keeps it per key, and LUT version 4 writes it
  per record.
- Version 4 keeps every earlier file valid: a file whose keys are all `stored`
  is still written at version 1, 2 or 3, so a round trip is byte-identical.
  Versions 1 to 3 read as `stored`. A reader that only knows 1 to 3 must refuse
  version 4 rather than misread a four-field record.
- Consumers: the resolver, the desktop application and the exporter read names
  through `Lut::entries`, `strings` and `unnamed`, which are unchanged. A name
  is still written only when hashing its text or its stem reproduces the key, so
  evidence never turns a candidate match into a filename. What evidence adds is
  the key's origin, available through `Lut::evidence`.
- Unmatched strings stay out of the LUT. Unclassified numeric values, whose
  namespace is unknown, are not written to either namespace file; the state
  keeps them and the run reports their count.

## Performance

Reproducible measurement of the extraction and write path, independent of
archive traversal:

```text
lforge discovery bench --payloads <dir> --state <new.sqlite> --temp <dir> --json
```

Two corpora: 12 real payloads extracted read-only from the installation
(7.4 MiB, mixed animation tables and binary resources), and 40 synthetic
payloads (200 MiB) built from the measured mix: one third random binary with
ASCII runs, one third UTF-16LE animation identifiers, one third XML documents of
asset paths.

| Corpus  | State     | Extract | Persist | Flush  | Reconcile | Total  | Rate       |
| ------- | --------- | ------- | ------- | ------ | --------- | ------ | ---------- |
| 200 MiB | fresh     | 4.8 s   | 5.9 s   | 0.05 s | 0.03 s    | 12.2 s | 16.4 MiB/s |
| 200 MiB | populated | 4.6 s   | 4.3 s   | 2.5 s  | 0.07 s    | 11.8 s | 17.0 MiB/s |

Before: 521 MiB in 4.8 hours, about 31 KiB/s, on the same class of payloads.

The full installation is a different picture. After 7.9 hours of wall time the
run had decoded 48 GiB, opened 832 archives and read 223,056 entries, with
4,230 s of processor time: an end-to-end rate of 1.7 MiB/s. The pipeline stages
the bench measures are not the limit; the time goes to opening and
authenticating each archive and to reading the installation, which the bench
deliberately excludes. Two defects surfaced only at this scale and are not yet
fixed: `active_seconds` counts a nested archive's time once per enclosing
archive, so the run reports 11 hours of activity for 7.9 hours of wall time;
and the write-ahead log had grown to 2.8 GB beside a 3.7 GB state file, which
needs a checkpoint strategy before a state this size is routine.

What changed:

- Discoveries buffer to a bounded batch (20k texts, 8 MiB of text, 60k
  occurrences, 8k hashes) and each batch is one transaction: candidates are
  inserted in text order, ids come back in one join driven by the batch table,
  and keys are computed only for texts the batch created.
- Every extracted string used to cost two candidate statements plus up to twelve
  key rows committed per entry. That is what the previous run spent 4.8 hours on
  for 521 MiB.
- The candidate shape policy rejects the four to eight byte ASCII runs that
  decoding a binary payload produces. In the previous run 1,897,189 of
  2,802,283 stored candidates were at most four bytes and the average length was
  4.8 bytes; most of them were not even ASCII. The policy keeps a run only when
  it is path-shaped, or an identifier of at least six bytes with a separator or
  at least twelve bytes. Parsed documents keep their field names at any length.
  Rejected runs are counted per entry and summed in the stats.
- Peak resident memory of a bench run stays under 200 MiB. The state grows by
  roughly 0.3 MiB per MiB of decoded payload at the measured density.

Remaining bottlenecks, in order: archive authentication and metadata decode,
which happen once per archive and sit outside the bench; payload-transform
verification, which probes up to 8 MiB per transformed row and tries each
candidate key state; and the candidate unique index, now the largest single
write cost inside a flush.

## Research

- Hash-bearing structures the scan extracts: RPF9 row name columns (`stored` for
  types 0, 11, 14 and 255; `candidate` for every other type), hexadecimal
  literals and hash-named numbers in structured payloads (`literal`).
- Established but not extracted: the texture dictionary record name hash and the
  drawable texture parameter `name_hash`. Both are 32-bit, both verify against
  joaat of their own text, and both are reachable through
  `archive resource --dictionary` and the drawable walk. The archive-wide scan has
  no resource pass, so their keys are missing from the run. This is the largest
  known gap and the next piece of work.
- Type 111 is the most common type in the sample (1647 rows) with both columns
  nonzero and no established class. Its rows are candidate keys: matched by
  width, never claimed as a class.
- Type 14: the first run saw types 0, 5, 11, 66, 89, 96, 111 and 255 and no type
  14 row at all. The reported string-table-plus-40-byte-record layout cannot be
  tested on this data, is not implemented, and is not published as a format.
- The unreadable script row is the only type 89 row in the installation: one
  chunk, encoding 2, 331,728 stored bytes, 1,310,720 logical, cipher type 17 with
  key id `0x1000002D`. No candidate keystream verifies under either range rule,
  the recovery scanner finds no zlib stream there, and the stored bytes are not
  plain zlib, raw deflate, LZMA or bzip2. Without a second type 89 row there is
  nothing to compare against, so the blocker stays open and the row is recorded
  as failed.

## Analysis

The third run is in progress from a clean state with the canonical baseline:

- State `F:\research\archive-string-hash-discovery\analysis3\state.sqlite`,
  temporary `...\analysis3\temp`, LUT output `...\analysis3\lut`.
- The baseline files are recorded in the run's report with their digests; 2483
  keys were loaded as `baseline` matching targets.
- At the last reading, 48 GiB decoded over 7.9 hours of wall time: 223,056
  entries of which 223,047 were scanned and 8 failed, 830 archives complete and
  one complete with failures, 9,349,437 distinct strings of which 8,486,059 are
  path-shaped, 171,043 matches over 150,230 keys, 22.0M key rows and 325,892
  hash rows. Types seen so far include 67, 73, 2, 3, 108, 6, 111 and 11.
- The run reports `complete` only when every input is complete, the walk was not
  truncated, no archive is pending or failed, and no entry failed. A run that
  visited everything but could not read some entries reports
  `complete_with_failures` and exits non-zero, so coverage and success cannot be
  confused.

Exact command:

```text
lforge.exe discovery scan "D:\GTA VI" ^
  --state F:\research\archive-string-hash-discovery\analysis3\state.sqlite ^
  --temp F:\research\archive-string-hash-discovery\analysis3\temp ^
  --executable "D:\GTA VI\game_scarlett_master.exe" ^
  --lut F:\research\archive-string-hash-discovery\analysis3\lut ^
  --baseline F:\research\archive-string-hash-discovery\baseline-c24095f ^
  --overwrite --json
```

Omit `--new-run` to resume. Only one writer may hold a state file; a second is
refused by an operating-system lock on `<state>.lock`.

## Not done

- The payload-level resource pass for the dictionary and drawable structures.
- Publication of a merged LUT. The research LUT files stay untouched until a run
  reports `complete`, and the run in progress has not finished.
- A second type 89 sample, and the chunk method its decoder would need.
