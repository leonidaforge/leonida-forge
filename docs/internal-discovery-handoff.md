# Archive string and hash discovery: handoff

State of the discovery pipeline after the review, hardening and first full
execution attempt. Written 2026-11-26.

## Result

The implementation is hardened and committed on `feat/archive-string-hash-discovery`.
The full run over `D:\GTA VI` is started and incomplete. It is resumable, and no
result is presented as complete.

## What changed

Commit `6697543` adds the LUT version 3 string record. A match whose text
reproduces the key but is not a usable relative path is written as
`HASH<TAB>TEXT<TAB>string`. Before, such a match produced an unnamed key and the
text was lost. Version selection is derived from the content: 3 when a string
record exists, 2 when only unnamed keys exist, 1 otherwise.

Commit `737f13c` fixes the key accounting and the state file. The row columns
are no longer published as keys in both namespaces for every type. Type 0
establishes the 64-bit column and types 11, 14 and 255 the 32-bit column; those
are stored keys. Every other type stores each nonzero column as a candidate key
that produces a name only when a text reproduces it. The state schema rises to
2 and records the requested inputs with size and modification time, the time
spent in each invocation, the pipeline version, baseline keys and per-record
export accounting.

Commit `068df1c` replaces the line splitting for TOML and YAML with real
parsers. A document that fails its parser is scanned and the entry records the
fallback. The line fallback no longer claims the document was parsed, which was
the reason a broken document looked like a successful parse.

The research note and the LUT format documentation are updated in
`research/names/README.md` and `research/formats/containers/rpf9/names.md`
(commit `d5fc551` in the research worktree).

## Verified by test

- 86 `rpf::names` tests, including the version 3 round trip, a filename not
  repeated as a string, the key-count invariant, TOML and YAML documents, and a
  malformed document that falls back to a scan.
- 64 CLI unit tests and the integration suites, including an unsafe path kept as
  a string, a changed root file read again, root inventory identity, and a
  checkpoint from another pipeline version invalidated.
- `cargo clippy --workspace --all-targets -- -D warnings` and
  `cargo test --workspace --locked` pass. The release binary builds.

## Established from archive data

- The repository install holds 109 files, 208.6 GB, of which 22 are RPF9
  archives totalling 150.2 GB.
- The nested archive `D:\GTA VI\script.rpf!/row:0` authenticates and lists two
  rows. Row 0 is not readable: it declares one chunk, encoding 2, logical size
  1,310,720 bytes and 331,728 stored bytes, and neither the transform verifier
  nor the recovery scanner finds a zlib stream in that region. The cause is not
  established. The run records it as a failed entry.
- In the first partial run, 1647 of 6540 stored row fields were type 111, which
  no published source classifies. This is why established-only classes leave
  most rows unnamed.

## Assumed, not established

- Candidate columns are recorded under the namespace their width selects. A
  name is only written when the text reproduces the value, so no name is
  invented, but the type still does not establish the class. State and reports
  keep the distinction.
- A type 14 payload was described in an earlier summary as a string table
  followed by 40-byte records whose first `u32` is the key of the same-index
  string, from one sample. That layout is not in the research corpus and no
  extractor was written. The generic scan already extracts the strings, and the
  type's 32-bit column is already a stored key, so only the pairing is missing.

## Run state

- State: `F:\research\archive-string-hash-discovery\analysis2\state.sqlite`
- Temporary: `F:\research\archive-string-hash-discovery\analysis2\temp`
- LUT output: `F:\research\archive-string-hash-discovery\analysis2\lut`
- Baseline: `F:\research\archive-string-hash-discovery\analysis\lut-merged`
- Progress log: `F:\research\archive-string-hash-discovery\analysis2\progress.log`

The run is incomplete: the input is pending, one archive is in progress, and no
LUT has been published to the research corpus. Resume with:

```text
lforge.exe discovery scan "D:\GTA VI" ^
  --state F:\research\archive-string-hash-discovery\analysis2\state.sqlite ^
  --temp F:\research\archive-string-hash-discovery\analysis2\temp ^
  --executable "D:\GTA VI\game_scarlett_master.exe" ^
  --lut F:\research\archive-string-hash-discovery\analysis2\lut ^
  --baseline F:\research\archive-string-hash-discovery\analysis\lut-merged ^
  --overwrite --json
```

Omit `--new-run` to resume. The research LUT files stay untouched until a run
reports `complete: true`.

## Measured throughput

The run extracts about 6,000 strings per MiB of decoded payload and writes one
candidate row per text plus up to four key rows. Observed rate is roughly
100 KiB of payload per second. The dominant cost is per-row statements against
SQLite state, not decompression. A batch commit across entries and a match at
insert time instead of a join would be the next step if the full installation
has to finish in hours rather than days.
