# Third-party notices

`lforge-bcpack` contains generated fixed format constants derived from public
sources. No game data is included.

## Microsoft silicon-rans

The MDU probability tables in `src/tables/entropy.rs` are generated from
`mdu_minirans.v` in
[microsoft/silicon-rans](https://github.com/microsoft/silicon-rans), used under
the MIT License. The generator records the file's SHA-256 in the table header.

## bcpack-rs

The BC1 endpoint window, BC1 quadrant codebook, BC1 index history, BC3/BC4/BC5
rank and preset tables, BC6H endpoint and index presets, BC7 control codes and
BC7 dictionary entries come from
[Ahmet-Dedeler/bcpack-rs](https://github.com/Ahmet-Dedeler/bcpack-rs) commit
`95da8ca`, `data/*.json`, used under the MIT OR Apache-2.0 license. The table
file headers label these values as reference decoder tables. The generator
records each source file's SHA-256 in the generated table header.

The application implements the reconstruction rules independently; it does not
vendor the reference decoder's source. The reference project's README and
`docs/findings/audit.md` describe its own SDK comparisons. Those private checks
are cited for context and are not reproduced here.

## BC6H layout tables

The BC6H bit-field, partition and prefix tables in `src/tables/bc6h.rs` follow
the public BC6H layout description used by the gta6x project
(MIT, Copyright (c) 2026 HolyRoses) and by bcdec
(MIT or Unlicense, Copyright (c) 2022 Sergii Kudlai). Only fixed format tables
are used; the reconstruction code is independently written.

## MIT license text

Copyright (c) Microsoft Corporation (silicon-rans).
Copyright (c) Ahmet Dedeler (bcpack-rs).
Copyright (c) 2026 HolyRoses (gta6x).
Copyright (c) 2022 Sergii Kudlai (bcdec).

Permission is hereby granted, free of charge, to any person obtaining a copy of
this software and associated documentation files (the "Software"), to deal in
the Software without restriction, including without limitation the rights to
use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of
the Software, and to permit persons to whom the Software is furnished to do so,
subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

`bcpack-rs` is offered under MIT OR Apache-2.0. Its Apache-2.0 text is at the
upstream repository's `LICENSE-APACHE`. bcdec is offered under MIT or the
Unlicense; either alternative is satisfied by the MIT notice above.