# Metadata Viewer acceptance

This page records the graphical acceptance of the desktop Metadata Viewer for
the four metadata forms this build decodes: `PSIN`/`LSCH`, `PSIN`/`PMAP`,
`RBF0` and `0DRP`. It names every resource by the canonical path the
application itself shows, states what the rendered window showed, and lists the
defects acceptance found, the corrections and their regression tests.

The decoders, the shared metadata API and the serialization contracts are not
changed by this work. The acceptance looked at the viewer: routing, row models,
rendering, interaction and lifetime.

## Tested revision

| Item | Value |
| ---- | ----- |
| Branch | `feat/metadata-viewer-acceptance`, based on `main` `65d9d62` |
| Graphical run | `7e1dcd2` |
| Review corrections | `b9a6313` (clipboard), `7d9c41a` (filter equivalence) |
| Builds | workspace debug and release binaries |
| Game installation | configured in the application, read only |
| Executable | the installation's `game_scarlett_master.exe` |
| Machine | Windows 11 Pro build 26300, NVIDIA GeForce RTX 4070 Ti, 1920 x 1080 (also exercised at the 720 x 420 minimum) |

The game installation was not written to. No resource was extracted into the
repositories, and no screenshot containing game content was committed. The
screenshots and the exported documents used during the run were kept outside the
repository.

## Evidence classes

Every claim below belongs to one of these classes, and the tables say which.

| Class | Meaning |
| ----- | ------- |
| Unit | A `cargo test` case with a synthetic document; no window. |
| Row model | A test of the row builder or the visible-row set; no window. |
| Rendered | A window was captured and inspected; content and layout were read from the image. |
| Interaction | Real mouse or keyboard input was sent to the rendered window and the resulting window or clipboard was read back. |
| Manual | A person looked at the window and described it. The machine run used automated input, so this class is not used. |

## Explorer routing

All four forms open the **Metadata Viewer** from the Explorer, decided by the
payload rather than by the extension or the declared RPF9 type. Each window
title and status bar carry the canonical resource identity.

| Check | Resource | Observed |
| ----- | -------- | -------- |
| `LSCH` opens the metadata viewer | `data.rpf!0x006DD6C9.zmt` | title `data.rpf!0x006DD6C9.zmt — Leonida Forge` (Rendered) |
| `RBF0` opens the metadata viewer | `data.rpf!data/ui/loose/map/data/gps.zmt` | title carries the full path (Rendered) |
| `0DRP` opens the metadata viewer | `data.rpf!0xAFD1D892.zmt` | title carries the identity (Rendered) |
| `PMAP` opens the metadata viewer | `data.rpf!0x00993680.zmt` | title carries the identity; PMAP toolbar counts (Rendered) |
| Nested archive resources | `data.rpf!0x058A926BFA92AB92.rpf!0x009F8717.zmt` | opened from the nested listing; identity preserved (Rendered) |
| Deep nested archive | `packs.rpf!0x323DF7EA46EC4C21.rpf!0x00245D34.zmt` | 57 MB archive entered; identity preserved (Rendered) |
| Text is still text | `common.rpf!data/levels/americas/water/ShoreWavePlacementData.xml` | **Text Viewer**: UTF-8, XML highlighting, 57,483 lines, 2.3 MB (Rendered) |
| Metadata is not opened as text | all metadata rows above | no text viewer window opened |
| Metadata is not opened as bytes by default | all metadata rows above | no binary inspector window opened |
| Bytes remain reachable | `data.rpf!0x006DD6C9.zmt` | entry menu offers **Open in Binary Inspector**; the window shows the decoded payload, not the metadata rows (Interaction) |

There is one viewer for metadata. No per-family viewer was introduced.

## Acceptance matrix

The row selectors from earlier handoffs were resolved against the current
canonical identities with `lforge archive ls`. The counts below are what the
rendered toolbar and status bar showed, and they agree with the CLI export of
the same resource where one was taken.

### PSIN / LSCH

| Canonical identity | Row | Document | Rows | Status |
| ------------------ | --: | -------- | ---: | ------ |
| `data.rpf!0x006DD6C9.zmt` | 41 | 124 structures, 12 enums, 83 blocks, 265 records, 37 roots | 5,943 | decoded |
| `data.rpf!0x337EDE3D.zmt` | 167 | 16 structures, 6 enums, 8 blocks, 22 records, 4 roots | 2,677 | decoded |
| `data.rpf!0x39FBA401.zmt` | 189 | 334 structures, 132 enums, 330 blocks, 61,646 records, 250 roots | 200,000 | decoded, row limit |
| `data.rpf!data/ai/vehiclelayoutsets.zmt` | 420 | 14 structures, 10 blocks, 4,022 records, 10 roots | 153,817 | decoded |
| `data.rpf!data/propcontainers/container_vehicles.zmt` | 457 | 48 structures, 14 enums, 40 blocks, 5,340 records, 15 roots | 26,583 | decoded |

The five documents together exercise schema structures, enums, primitive
scalars, arrays of records and references, inline arrays, maps and map entries,
candidate names (`0x299717F2 · golf`), opaque values, wide bit sets
(36,317 in `0x39FBA401`), and two unresolved references in `0x39FBA401`.

### Partial PSIN / LSCH

| Canonical identity | Row | Observed | Evidence |
| ------------------ | --: | -------- | -------- |
| `data.rpf!0x2B9589F4.zmt` | 143 | `partial`, 17 structures, 19 blocks, 771,214 records, 6 issues, 200,000 rows, row limit | Rendered |
| `data.rpf!0xE46DFF45.zmt` | 611 | `partial`, 2 structures, 12 blocks, 4 issues, 75,763 rows | Rendered |
| `data.rpf!0x76F7B4DF.zmt` | 338 | `partial`, 47,266 rows; block 10 shown as `unsupported` with `the block does not end with a NUL` | Rendered, Interaction (filter `unsupported`) |

The third document is the 55-byte text pool without a terminating NUL. The
unsupported block is a warning row; it is not dropped.

### RBF0

| Canonical identity | Row chain | Observed | Evidence |
| ------------------ | --------- | -------- | -------- |
| `data.rpf!data/ui/loose/map/data/gps.zmt` | `data.rpf!671` | 30 elements, 41 names, depth 3, 187 rows, decoded | Rendered |
| `data.rpf!0x058A926BFA92AB92.rpf!0x009F8717.zmt` | `data.rpf!0!0` | 347 elements, 9 names, depth 3, 703 rows, decoded | Rendered |
| `data.rpf!0x7586DD004DE05E68.rpf!0x35659497.zmt` | `data.rpf!21!253` | 68,398 elements, 50 names, depth 20, 130,968 rows, decoded | Rendered |

Element names are the payload's own names, not inferred candidates. Attributes,
text nodes and number classes are shown with their reading (`250 · integer`,
`20 · double`). The largest document is the 2,372,401-byte payload the format
census found; it is fully materialised because 130,968 rows is below the row
cap.

### 0DRP

| Canonical identity | Row chain | Observed | Evidence |
| ------------------ | --------- | -------- | -------- |
| `data.rpf!0xAFD1D892.zmt` | `data.rpf!476` | 182 structures, 38 enums, 186 blocks, 192,488 records, 0 texts, 200,000 rows, decoded, row limit | Rendered |
| `data.rpf!0x0C8F5AD65275E37D.rpf!0x0A3F3D02BA0CA848.zldbmt` | `data.rpf!2!790` | 4 structures, 4 blocks, 19 records, 16 texts, depth 2, 219 rows, decoded | Rendered |
| `packs.rpf!0x323DF7EA46EC4C21.rpf!0x00245D34.zmt` | `packs.rpf!6!0` | 5 structures, 6 blocks, 8 records, depth 2, 198 rows, decoded | Rendered |

The last document is a vehicle-metadata resource: the vehicle archive is the
same 57 MB archive the vehicle-metadata workstream uses, entered read only. Its
resource is opened in the existing viewer; no vehicle semantics were added.

### PSIN / PMAP

| Canonical identity | Row | Observed | Evidence |
| ------------------ | --: | -------- | -------- |
| `data.rpf!0x00993680.zmt` (data.rpf row 42) | 42 | 20 types, 5 instance blocks, 167 records, 919 rows, decoded; `STNS` identifier section | Rendered |
| `data.rpf!0xA1388A4C.zmt` (largest PMAP) | 445 | 41 types, 18 instance blocks, 3,321 records, 18,843 rows, decoded | Rendered |
| `packs.rpf!0x27E5D546.zmt` (STDN) | 80 | 224 types, 178 instance blocks, 10,806 records, 41,182 rows, decoded; `STDN` section 680 entries shown | Rendered, Interaction (filter `STDN`) |
| `packs.rpf!0xC4E67A06.zmt` (partial) | 145 | `partial`, 68 rows, 1 issue; block shown as `opaque` with `the block length is not a whole number of records` | Rendered |

The PMAP rows show type ids and field-name hashes as hashes, with a candidate
beside a hash when the catalog has one, the declared extent, the interpreted
value or the bytes the decoder kept (`value not established`).

## Initial window and content

For every resource in the matrix the window opened, the title named the
canonical resource, the toolbar showed the filter and the three actions, the
status bar showed the document status, the row count and the naming summary,
and the first viewport contained document rows.

| Check | Result |
| ----- | ------ |
| Row area receives layout space (the flex-column defect) | rows drawn in every window opened during the run, including the three 200,000-row documents (Rendered) |
| No blank content area for a non-empty document | none observed (Rendered) |
| Loading state | `Reading the document…`, centred `Reading the metadata document.`, `loading · 0 rows` (Rendered) |
| Empty or filtered-empty state | `No row matches the filter.` with `Clear the filter to see the whole document.` (Rendered) |
| Long names and values | clipped at the right edge, never wrapped into the next row (Rendered) |
| Minimum size 720 x 420 | toolbar, rows and status bar remain usable; summaries truncate (Rendered) |
| Truncation marker | `row limit reached` in the status bar of the 200,000-row documents (Rendered) |

The row list keeps its height because it sits in a flex column that takes the
space between the toolbar and the status bar; the wrapper comment states why.
`content_area` has unit tests for the loading, failed, empty and filtered-empty
states. The layout itself has no automated test, so the flex column was re-read
in every window of this run.

## Expansion and collapse

Expansion was exercised with the mouse and the keyboard on `0x39FBA401`,
`vehiclelayoutsets`, `container_vehicles`, `0xAFD1D892` and the 68,398-element
RBF0 document.

| Action | Result | Evidence |
| ------ | ------ | -------- |
| Click a structure row | folds and unfolds; the clicked row stays selected | Interaction |
| Click a nested group | folds independently of its siblings | Interaction |
| Right arrow | unfolds the selected row | Interaction |
| Left arrow | folds it; on a leaf it moves to the parent | Interaction |
| Enter | toggles the selected row | Interaction |
| **Expand** | clears every fold; bounded on 200,000 rows | Interaction |
| **Collapse** | folds every group; the 200,000-row document drops to four rows | Interaction |
| Expansion and the row cap | expanding never creates rows past the 200,000-row cap; the status bar keeps `row limit reached` | Rendered |

An expandable row shows `N below`; the count is the rows it folds away.

## Filtering

Filtering matches the row label and the detail line, case-insensitively. It
searches the materialised rows: the decoded document truncated to the viewer's
200,000-row cap, and at most 512 children per collection. Rows the cap or the
child limit omitted are neither shown nor searched, and the viewer does not
claim otherwise.

| Query | Document | Result | Evidence |
| ----- | -------- | ------ | -------- |
| `hash32` | `0x006DD6C9` | matching value rows with their ancestors | Interaction |
| `0x5B26CAAD` | `vehiclelayoutsets` | matching hash rows | Interaction |
| `golf` | `vehiclelayoutsets` | array elements whose candidate name is `golf` | Interaction |
| `type` | `0xAFD1D892` | label and detail rows that state a type, with their ancestors | Interaction |
| `unsupported` | `0x76F7B4DF` | the unsupported block row | Interaction |
| `STDN` | `packs.rpf!0x27E5D546` | the `STDN` identifier section | Interaction |
| `record 0 of` | `container_vehicles` | map-entry rows | Interaction |
| `zzzznotfound` | `0x006DD6C9` | `No row matches the filter.` | Interaction |
| cleared | all | the whole tree returns | Interaction |

Selection stays on a shown row: when the filter hides the selected row the
selection moves to the last shown row, so copying and the next key press act on
what is displayed (`Unit`: `a_selection_beyond_the_shown_rows_moves_inside_them`).

Responsiveness, measured from the key event to the first repainted frame:

| Build | Document | Rows | Matches for `type` | Repaint |
| ----- | -------- | ---: | -----------------: | ------: |
| debug | `0xAFD1D892` | 200,000 | 41,163 | 0.6 s (with 100 ms sampling) |
| release | `0xAFD1D892` | 200,000 | 41,163 | 0.25 s (with 20 ms sampling) |
| debug, row model only | `0xAFD1D892` | 200,000 | 41,163 | 218 ms |

Before the correction the same scan took 15.1 s per filter change in a debug
build and the window stopped responding while twenty keystrokes queued.

The one-pass filter is compared with the scan it replaced: on every metadata
form's synthetic tree, and on the real 200,000-row document when
`LF_TEST_METADATA_BLOB` is set (`the_one_pass_filter_matches_the_scan_it_replaced`).

## Keyboard navigation

Keys were sent to a window that owned the foreground, and the resulting row was
read from the clipboard.

| Key | Behaviour | Evidence |
| --- | --------- | -------- |
| Up / Down | move one row | Interaction |
| Page Up / Page Down | move one viewport of rows, less one row of context | Interaction; 30 rows at 760 px |
| Home / End | first / last shown row when the tree has focus | Interaction |
| Left / Right | fold / unfold the selected row | Interaction |
| Enter | toggle the selected row | Interaction |
| Escape | no action; the viewer does not assign one | Interaction |
| Ctrl+C | copies the selected row | Interaction |

While the filter has focus, Down, Up, Page Up, Page Down and Ctrl+C reach the
tree; Left, Right, Home and End stay with the filter and move its caret.
Clicking a row moves the focus to the tree.

## Clipboard

The clipboard was read after each copy. The text is the row's value with its
stored identifier; where the detail line shortens a sampled value, the copy does
not.

| Row | Copied text | Evidence |
| --- | ----------- | -------- |
| Structure | `structure 0x0E98123A  104 bytes, 29 fields  ·  signature 0x6C8D656A, flags 0x00000200` | Interaction |
| Field | `0x2F43BD92  type 0x0075  ·  offset 0  ·  16 B  ·  aux 0x00010000` | Interaction |
| Element descriptor | `element descriptor (field 0x00000100)  type 0x004A  ·  offset 0  ·  no storage  ·  aux 0x00000000` | Interaction |
| Field value (opaque) | `0x74AB3AB5 = type 0x0014 opaque, 4 B (population)  ·  50 00 00 00` | Interaction |
| Array row | `0x4D48411D = array[5] of hash32 0x44623884, 0x299717F2  ·  golf, 0x89F230A2 … (2 more)` | Interaction |
| Map entry | `[0]  block 38 record 0 of 0x00000101 at offset 0` | Interaction |
| Bitset | the row detail: every set bit index and the kept byte count; copied by the same `label = detail` path that was verified on the other value rows | Rendered, Interaction (other value rows) |
| RBF0 text | the stored text, unshortened | Unit: `an_rbf0_text_row_copies_the_whole_text` |
| Sampled value (16 B) | every byte, while the detail line keeps `… (4 more)` | Unit: `a_sixteen_byte_opaque_value_copies_every_byte`, `a_pmap_opaque_value_copies_every_byte`, `an_rbf0_byte_value_copies_every_byte` |

A candidate name is copied beside its hash, never instead of it. An ambiguous
hash copies `ambiguous (N candidates)`, not one spelling. A wide bit set copies
its set bits and the byte count, so the low 64 bits are never presented as the
whole set. A value the row only samples — an opaque field, a kept array element,
a pool entry, an RBF0 byte value — is copied whole; the shortened detail stays a
rendering concern.

The clipboard never carries more than one row. A row's copy is built when the
row is built, so copying does not decode, re-read or serialize the document.

## Partial, failed and opaque documents

| State | Observed | Evidence |
| ----- | -------- | -------- |
| Structurally decoded with opaque values | opaque rows show the type word, width, evidence class and the kept bytes; status stays `decoded` | Rendered |
| Partially decoded | status `partial`, issue count in the status bar, issues as warning rows | Rendered |
| Truncated by the value budget | `partial` plus the issue that names the fault | Rendered |
| Unsupported block | `block N · unsupported` warning row with the decoder's reason | Rendered |
| Unresolved reference | `type … not read (category)` warning row with the kept bytes | Rendered |
| Failed load | `This metadata document cannot be decoded.` with the reason; unit-tested | Unit |
| Closing while loading | the window closes; the explorer stays responsive; reopening the same resource loads normally | Interaction |

Opaque values do not imply a structural failure: `0xAFD1D892` is `decoded` with
opaque fields, and its status stays `decoded`.

## Linked records and opaque values

| Check | Result | Evidence |
| ----- | ------ | -------- |
| A link identifies its target | `[0] block 38 record 0 of 0x00000101 at offset 0` | Rendered |
| Available and unavailable targets | `map[N] of entries … · K unavailable`; unavailable links are counted and shown in the warning tone | Rendered |
| Order is preserved | map entries and array elements are listed in stored order | Rendered |
| Duplicate map keys | each entry is its own row; duplicates stay visible | Rendered |
| Shared records do not expand repeatedly | a link row is a leaf; following a link is not implemented, so no cycle can be walked | Rendered |
| Reference cycles | cannot freeze the viewer: rows come from the decoded records, not from a runtime walk | Unit, Rendered |

Record navigation is not implemented. A link identifies its target; the viewer
does not jump to it. This is a limitation, not a new feature added here.

## Large documents

| Document | Rows | Window | First rows | Working set | Notes |
| -------- | ---: | -----: | ---------: | ----------- | ----- |
| `vehiclelayoutsets` | 153,817 | 0.76 s | by +2 s | 165 MB (debug) | below the cap; fully materialised |
| `0xAFD1D892` | 200,000 | not timed | not timed | 168 MB (debug), 135 MB (release) | row limit reached; 192,488 records in the document |
| `0x39FBA401` | 200,000 | not timed | not timed | 148 MB (debug) | row limit reached |
| `0x35659497` (RBF0) | 130,968 | not timed | not timed | not measured | 68,398 elements, depth 20 |

The only window-open latency that was timed is `vehiclelayoutsets`: the window
existed 0.76 s after the double-click and showed rows when the capture was
taken two seconds later. Filter latency is in the filtering table above.

The virtualized list builds elements only for the visible range; scrolling to
the end of a 200,000-row document stays smooth. The row cap was not raised, and
the decoder limits were not changed.

The CLI document export is a separate path: `vehiclelayoutsets` produced
266 MB of JSON in 211 s and `0xE46DFF45` produced 281 MB in 341 s. That is the
known serialization cost, not a viewer cost; the viewer consumes the typed
document directly.

## Window lifetime

| Action | Result | Evidence |
| ------ | ------ | -------- |
| Open, close, reopen the same resource | loads again; filter empty; selection at the first row | Interaction |
| Two viewers at once (`LSCH` and `0DRP`) | independent documents, independent filters and selections | Interaction |
| Close the second viewer | the first stays usable | Interaction |
| Close the last viewer | the Explorer stays; the application stays alive | Interaction |
| Close while loading | closes; the Explorer stays; reopening works | Interaction |
| Memory after closing a 200,000-row viewer | 148 MB down to 104 MB | Interaction |
| Repeated open/close | not measured beyond the one cycle above | - |

Working set does not return to its pre-open value; the retained pages are the
Explorer's index of `data.rpf`, not a demonstrated leak.

## Defects and corrections

| Defect | Correction | Commit |
| ------ | ---------- | ------ |
| The filter could not be focused: clicking it focused the tree instead, so filtering was unreachable | the text field keeps the click that focuses it | `231c751` |
| Page Up and Page Down did nothing | paging moves one viewport, less a row | `ab7072f` |
| A filter could hide the selected row, leaving the selection past the end | the selection is clamped to the shown rows | `ab7072f` |
| Filtering a 200,000-row document took 15 s per keystroke and the window stopped responding | one-pass ancestor marking and an allocation-free ASCII fold | `4e8454f` |
| A map-entry copy kept only the structure hash | the copy carries the target block, record, structure and offset | `6fcba47` |
| An RBF0 text row copied the shortened detail line | the copy is the stored text | `6fcba47` |
| A value the row samples copied only its first 12 bytes | the copy carries every byte; the detail keeps its marker | `b9a6313` |

Regression tests were added in `7e1dcd2`, `b9a6313` and `7d9c41a`:

| Test | Covers |
| ---- | ------ |
| `a_page_is_one_viewport_of_rows_less_one` | the page size |
| `a_selection_beyond_the_shown_rows_moves_inside_them` | the clamp |
| `a_map_entry_copy_identifies_its_block_and_record` | the map-entry copy |
| `an_rbf0_text_row_copies_the_whole_text` | the RBF0 text copy |
| `a_sixteen_byte_opaque_value_copies_every_byte` | a PSIN sampled value |
| `a_pmap_opaque_value_copies_every_byte` | a PMAP sampled value |
| `an_rbf0_byte_value_copies_every_byte` | an RBF0 byte value |
| `the_one_pass_filter_matches_the_scan_it_replaced` | the one-pass filter on every form |
| `profile_large_document_filter` (ignored, `LF_TEST_METADATA_BLOB`) | row build and filter cost, and the same equivalence on a real 200,000-row document |

## Post-review spot-check

After the review corrections and the rebase onto `main` (a no-op: `main` was
still `65d9d62`), the release build was opened again in the interactive session
and the corrected behaviour was exercised on the named resources.

| Resource | Form | Check | Result |
| -------- | ---- | ----- | ------ |
| `data.rpf!data/ai/vehiclelayoutsets.zmt` | LSCH | filter `structure 0x00000100`, Down, Ctrl+C, **Copy Row**, clear, Home + Page Down | two matching rows; the copied row carried the structure hash, size, field count and signature; clearing restored the whole tree; Page Down moved one viewport; both copy paths agreed |
| `data.rpf!data/ui/loose/map/data/gps.zmt` | RBF0 | filter `text`, Down to a text row, Ctrl+C | `shoorting_rodgers`, the stored text |
| `data.rpf!0xAFD1D892.zmt` | 0DRP | filter `opaque`, copy | `0x4363C5D0 = type 0x024F opaque, 8 B (population)  ·  D9 8C 99 4F E7 7A 0E 79` |
| `data.rpf!0xA1388A4C.zmt` | PMAP | filter `value not established`, copy | `0x19229F1B = 4 B  ·  01 00 00 00  ·  value not established` |
| `data.rpf!0xE46DFF45.zmt` | partial LSCH | open, filter `array[`, copy | status `partial · 75,763 rows · 4 issues`; rows and links rendered; the copy carried the record |
| `packs.rpf!0xC4E67A06.zmt` | partial PMAP | filter `value not established`, copy | the 16-byte value copied whole: `00 00 00 02 00 00 00 01 00 00 00 02 00 00 00 00`; the detail still reads `… (4 more)` |

No RBF0 text node longer than 160 bytes was found in the examined documents
(the longest is 73 bytes in the 68,398-element document), so the unshortened
copy of a long node is covered by the unit test; the clipboard path itself was
exercised in the window. The spot-check screenshots were kept outside the
repository.

## Regression validation

| Check | Result |
| ----- | ------ |
| `cargo test --workspace` | 1,808 passed, 0 failed, 48 ignored, 42 suites |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `cargo fmt --all --check` | clean |
| `cargo build --workspace --release` | 3 m 24 s for the first full build; 49.6 s after the review fixes |
| CLI exports, `leonida-forge.psin-document/3` | 5 documents, all `OK` |
| CLI exports, `leonida-forge.odrp-document/3` | 1 document, `OK` |
| CLI exports, `leonida-forge.rbf0-document/1` | 2 documents, `OK` |
| CLI exports, `leonida-forge.pmap-document/1` | 3 documents, `OK` |
| Exhaustive `data.rpf` inventory | not repeated: no shared decoder, metadata API or serialization code changed |

The ignored tests are the corpus surveys that need the game installation or an
environment variable; none failed, and none were skipped silently.

## Remaining limitations

- Filtering searches the materialised rows only: at most 200,000 rows and at
  most 512 children per collection. Omitted rows are not searched.
- A link row identifies its target but does not navigate to it.
- Alternative candidate names and candidate provenance are not inspectable in
  the viewer; an ambiguous hash shows its candidate count only.
- While the filter has focus, Left, Right, Home and End move the filter caret
  rather than the tree selection; Down, Up, Page Up, Page Down and Ctrl+C reach
  the tree.
- Row and decoder limits were left as they are. A document that exceeds the row
  cap is marked `row limit reached` rather than shown in full.
- The document export path can produce very large JSON for large `LSCH` and
  `0DRP` documents; the viewer does not use it.

## Acceptance status

Graphical acceptance is complete for the four metadata forms on the tested
revision: every resource in the matrix was opened in a real window, its content
was read from rendered frames, and the interactions listed above were performed
with real input. Seven defects were corrected with regression tests.

The branch is integrated into `main` by fast-forward. Nothing is pushed.
