# libth

libth is a terminal history library. It records a terminal's screen into an
archive that plays forward and backward from any moment. It also records a
shell's text as lines, which reflow to any width. [Backmux](https://github.com/RchGrav/backmux)
records every terminal with it.

[SPEC.md](SPEC.md) is the contract: the archive format, the screen state,
and the C interface. Its amendments, at the end, record each change since
the specification was written, with the reason and the measurements.

## Build

libth is a Rust crate whose library is named `th`. It builds as a Rust
library and as a static library for C programs, which include
[include/th.h](include/th.h).

```sh
cargo build --release
cargo test
```

`cargo build --release` writes `target/release/libth.a`. The native build
compiles the Zstandard C library into it, so it needs a C compiler. The
tests are the conformance suite of SPEC.md, section 19.1.

A WebAssembly build (`--target wasm32-unknown-unknown`) reads archives but
does not write them. It decodes Zstandard with ruzstd, a Rust decoder, and
leaves out the writer.

## Archive version

The archive format is version 4. A reader rejects every other version;
libth does not convert older archives.

## Example

`examples/thst_text.rs` prints the screen of an archive at a moment as
text, or finds the first moment that shows a given text:

```sh
cargo run --release --example thst_text -- FILE.thst 12.5
cargo run --release --example thst_text -- FILE.thst --when "build finished"
```

## Record a terminal

`examples/threc` records a terminal session and saves it as one HTML
page. The page plays in a browser with no server and no other file.

```sh
cargo run --release --example threc                         # your shell
cargo run --release --example threc -- -o demo.html -- htop # one command
```

The recording ends when the command ends. `threc` uses recording
format 5 (`src/rec`): SPEC.md, amendment A17, describes it.

## License

Apache License 2.0. See [LICENSE](LICENSE).
