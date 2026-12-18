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

The THST archive format is version 5. Readers reject every other version.
libth does not convert older archives. Screen playback requires THK6 chunks.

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
format 6. See [SPEC.md](SPEC.md) for the chunk format and mouse layer.

## Export an offline HTML player

See the [player specification](PLAYER.md) for controls, chapter assembly,
interactive history, display geometry, scripting and test coverage.

Run the exporter directly from this checkout. The result plays offline
and needs no Backmux installation.

```sh
cargo run --locked --release --example th -- export session.th5 -o player.html --views all
cargo run --locked --release --example th -- export session.th5 -o small.html --views terminal --no-filter --no-pointer
```

The default includes Terminal and Classic (4:3). Use `--aspect 16:9`
for Wide, or select the exact set with `--views terminal,classic,studio,wide,lcd`.
Search and CRT artwork are separate compressed modules. Only the selected
modules travel with the recording. Use `--no-crt` to start in Terminal
when it is included.

Embed the page in an iframe with `allowfullscreen`, or add `--fragment`
and include the resulting section in the host HTML at page load. The host
must allow inline scripts and styles. In the player document, try

```js
const p = document.querySelector('[data-th-recording]').thPlayer
if (p.getViews().includes('wide')) {
  p.setScene({view: 'wide', angle: -29, zoom: 0, duration: 0.6})
}
```

For a scripted opening, pass `--presentation intro.json` with a cue
followed by a handoff to the viewer.

```json
{"actions":[{"at":0,"action":"scene","view":"classic","angle":25},{"at":0,"action":"handoff"}]}
```

Rust callers can set `rec::html::HtmlOptions.views` to
`VIEW_TERMINAL | VIEW_WIDE`. C callers can pass the equivalent
`TH_VIEW_TERMINAL | TH_VIEW_WIDE` to `th_play_export_html_views_fd`.
See [SPEC.md](SPEC.md) A37 and A39 for masks and camera ranges.

## Chapters and programmable controls

```sh
th export intro.th5 --chapter "Introduction" --clip demo.th5 --chapter "Walkthrough" \
  --views terminal,lcd,studio --no-crt -o tour.html
```

Each input can have its own sibling `.thst` for reflow and search.
The player loads one copy of its code and uses a single clock for all
chapters. Search operates on the active chapter. The recording carries
the original Format 6 events. Omit the pointer renderer with
`--no-pointer`. Add `--stream` to use `attachStream` with your transport.
The page makes no connection by itself.

```js
const player = THPlayer.first()
player.setScene({view:'lcd', preset:'ark', mode:'transition', reveal:true})
const unbind = player.bind('power', () => {
  player.goToChapter((player.getState().chapter + 1) % player.getChapters().length)
})
// Call unbind() to restore the power switch.
```

`getPointer()` reads the last sampled cell and interpolated position.
`showPointer(false)` hides it. Listen for `th:ready`, `th:chapter` and
`th:control` on the player section or an ancestor. A presentation can
address a chapter with `{"at":3,"action":"chapter","index":1}`.
See `examples/pointer.rs` for two reproducible synthetic recordings.

## License

Apache License 2.0. See [LICENSE](LICENSE).
