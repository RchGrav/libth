# libth

- [SPEC.md](SPEC.md) is the contract. Change the specification with the
  code: a change to the archive format, the screen state or the C interface
  gets an amendment at the end of SPEC.md, with its reason and, where it
  changes sizes or speed, its measurements.
- A change to the archive format bumps the version in the file header
  (`FILE_VERSION` in `src/record.rs`). Readers reject every other version.
- No file over 500 lines. A file a person or an agent can read whole is one
  they can change safely. Split by responsibility, never mechanically at
  line 500. The CI workflow checks it.
- Write prose (documentation, comments, commit messages) by
  [TASTE.md](TASTE.md).
- Before a change is done, run `cargo test` and
  `cargo clippy --all-targets -- -D warnings`, and build the WebAssembly
  target: `cargo build --lib --target wasm32-unknown-unknown`.
