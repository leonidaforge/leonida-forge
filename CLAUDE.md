## Documentation and code quality

- Prefer working code over documentation about the code.
- Keep documentation minimal, factual, and useful.
- Do not create documentation files unless explicitly requested or required to understand, build, or use the software.
- Do not create ADRs, implementation summaries, phase reports, progress logs, or planning documents by default.
- Do not document obvious implementation details that can be understood directly from the code.
- Use the README for installation, development commands, and essential project information.
- Document complex behavior close to the relevant code.
- Update existing documentation instead of creating new files.
- Do not repeat the same information across multiple files.
- Treat Git history, issues, and pull requests as the record of development.
- Keep comments minimal. Explain non-obvious behavior, constraints, and workarounds, not what the code already expresses.
- Avoid speculative abstractions, placeholder implementations, and unnecessary boilerplate.
- Before finishing, remove redundant comments, unused abstractions, and documentation that adds no practical value.
- Report implementation results in the final response, not in committed Markdown files.

Write documentation for developers who need to use or maintain the software, not to demonstrate that work was completed.

## Documentation ownership

This repository owns documentation of the software: crate and module architecture, CLI and desktop behaviour, viewers, caching, performance, error handling, application capability, implementation tests and development workflow.

- GTA VI formats, cryptography, engine mechanisms and build-specific findings belong to the research repository. Link to it; do not restate a format specification here.
- Export architecture, dataset generation, package schemas and preview workflows belong to `exporter`. Import, database, public data model and API belong to `website`.
- A statement about our software is not a game research finding, even when the software operates on game data. A successful parse or render does not prove that a format is understood.
- State a capability for what it is. A structural parse is not a semantic decode, and a recognition is not support.
- A shared contract has one authoritative owner. The other side links to it rather than copying it.
- Do not create phase reports, handoff documents or progress logs. Git history is the record.

## Project rules

- Leonida Forge targets GTA VI only. Treat its file formats, natives and scripts as unknown until verified. Never invent format details, archive entries or research results.
- Tests MUST use synthetic data. Never commit game files or data extracted from them.
- BCPack format constants: for the BCPack decoder only, lawfully usable externally derived fixed values (probability tables, codebooks, endpoint presets, dictionaries, index histories, control tables and similar magic values) MAY be used as named constants. Their independent derivation and native bit-exact validation MAY be deferred. Keep them in a dedicated module with meaningful names, explicit dimensions and bounds. Cover them with reproducible native, synthetic and comparison tests. Do not present an unverified constant or a comparison result as independently established format knowledge. This exception does not permit copying or porting external source code, committing game data, inventing entries, accepting unverified algorithmic rules, or ignoring licenses and attribution obligations. Algorithmic rules still require independent verification through native data or reproducible tests.
- Crate boundaries:
  - `crates/core` MUST NOT depend on GPUI or wgpu.
  - `crates/renderer` MUST NOT depend on GPUI.
  - `apps/cli` MUST NOT initialize GPUI or wgpu.
- GPUI comes from a pinned Zed git revision. Bump `gpui` and `gpui_platform` together, and check Zed's `[patch.crates-io]` for entries that the root `Cargo.toml` must mirror.
- File access MUST be read-only. Never write to, rename or delete anything inside a workspace root. Settings go to `%APPDATA%` only.
- Keep the desktop UI thread free of blocking work. Filesystem access, image decoding and rendering run on background threads.
- Before committing, run the CI checks: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- Commit messages follow Conventional Commits.

## Git and integration

- Work on a dedicated branch in an isolated worktree. Do not edit another workstream's worktree.
- Keep history linear. Merge commits are prohibited. Never merge `main` into a feature branch; rebase onto it.
- Do not push or fast-forward `main` without explicit maintainer approval.

## Development workflow

Development is feature-driven.

- The user defines or approves a feature. Implement it from the established format knowledge when that knowledge exists.
- A numbered research backlog is knowledge, not a queue. Do not start a research iteration on your own.
- When a missing fact blocks a feature, name that fact precisely and propose a focused research request for approval. Do not invent behavior to avoid the request.
- State a capability for what it is: recognized, structurally inspected, parsed, integrity verified, decoded, reconstructed at byte level, partial, ambiguous, unsupported, malformed or not evaluated. A structural parse is not a semantic decode.
