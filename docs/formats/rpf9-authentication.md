# RPF9 metadata authentication

How Leonida Forge runs the RPF9 validation chain, recognises the cipher provider
and opens authenticated metadata. This is application documentation. The chain
itself, its cipher spans, signature rule and payload transform are researched in
the research repository, `cryptography/rpf9/README.md`.

## Where the code lives

| Module | Role |
| ------ | ---- |
| `crates/rage9/src/rpf/metadata/transform/` | Span runner, descriptor parsing, `Cipher` and `CipherSource` |
| `crates/rage9/src/rpf/metadata/recognize/` | Structural recognition of the static key registry and the static cipher descriptor |
| `crates/rage9/src/rpf/metadata/provider/` | Fixed-table recognition, encoded block operation and archive-dependent candidate selection |
| `crates/rage9/src/rpf/metadata/probe.rs` | Bounded step-1 compatibility probe and `A`-table validation |
| `crates/rage9/src/rpf/metadata/signature.rs` | Signature record, message spans, key resolution and double-hash verification |
| `crates/rage9/src/rpf/metadata/verify.rs` | Steps 1, 2, 4 and 5, the trust classification and authenticated metadata opening |

`verify::open_authenticated` returns parsed metadata only when the signature
verifies and the decoded table parses. The type boundary keeps unverified bytes
out of the trusted reader.

## Trust states

| State | Meaning |
| ----- | ------- |
| Processed metadata | The table was transformed by the engine and needs the executable |
| Authenticated | The chain ran, the signature verified and the table parsed |
| Decoded but unsigned | The table parsed, but no signature verified and it is not trusted |
| Rejected | The chain or the signature failed |

Decoded but unsigned metadata is reported separately and never unlocks the
trusted path. Native listing requires authentication for processed metadata;
unprocessed metadata remains readable without an executable.

## Commands

```text
lforge archive probe <archive> --executable <exe>
lforge archive metadata <archive> --executable <exe> --entries
lforge archive extract <archive> --executable <exe> --row <n> --output <file>
```

`probe` reports the recognition, signature, archive-pass and trust stages.
`metadata` lists native rows. `extract` writes a supported payload.

## Safety

The executable is opened read-only. Nothing is downloaded, no key service is
used, and no key material is stored. The recogniser fails explicitly when it
finds no compatible state, so a changed or unrelated executable does not
authenticate.

The published format rules and the evidence for them stay in the research
repository. This document records how the application implements them, not what
the game's bytes mean.
