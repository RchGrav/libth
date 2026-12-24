# libth

- [PINOT5.md](PINOT5.md) and [../../docs/pinotcord-spec.md](../../docs/pinotcord-spec.md)
  define the active Pinot Unified / v3.0 contract alongside [SPEC.md](SPEC.md)
  (Format 6 archive contract). Change the specification with the code: any
  change to the wire protocol, chunk format, screen state, or C interface gets
  an amendment in the spec with its reason and, where it changes sizes or
  speed, its measurements.
- Non-negotiable Pinot invariants:
  - Zero-cost silence (`0 B`, zero blocks, zero disk writes for idle beats).
  - Event-driven Clear Hold and DEC Mode `?2026h` sync latched across
    `SIGWINCH` bursts.
  - Strict `50%` two-buffer (`spatial_kf` + `spatial_curr`) promotion cascade.
  - Independent `2–4 B` resting cursor (never `CURSOR_XOR`).
  - 1-bit adaptive `Cell-XOR | 6-Layer Byte-Plane XOR` packed into the payload
    length varint (`varint((payload.len() << 1) | mode)`).
  - Dual-Primary `ED 3` 1D Carry-EOL 1:1 no-wrap scrollback (no viewer
    soft-rewrap for width-summarizing apps).
  - Dynamic `>= 5`-row bottom chatbox protection so wrapped prompt input never
    leaks into scrollback.
  - Never mutate or fabricate PTY output sent to the live terminal.
- A change to the archive format bumps the version in the file header
  (`FILE_VERSION` in `src/record.rs`). Readers reject every other version.
- No file over 500 lines. A file a person or an agent can read whole is one
  they can change safely. Split by responsibility, never mechanically at
  line 500. The CI workflow checks it.
- Before a change is done, run `cargo test` and
  `cargo clippy --all-targets -- -D warnings`, and build the WebAssembly
  target: `cargo build --lib --target wasm32-unknown-unknown`.
