# libth

[Backmux](https://github.com/RchGrav/backmux) uses libth to record and
replay terminals, stream their screens, and send keyboard, mouse and
resize events back to a running program. One sequence of terminal moves
drives forward playback, rewind, search and scrollback.

[pinotcord-spec.md](../../docs/pinotcord-spec.md) defines the format, state and interfaces. See
[PLAYER.md](PLAYER.md) for the HTML player.
for live control.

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
tests use Node.js to check browser and native playback against each
other. The read-only WebAssembly build targets `wasm32-unknown-unknown`.

## Recording and playback

A `.th6` file starts with `THREC006`. Its `THK6` chunks contain screen
checkpoints and changes at 16 beats per second. Each chunk spans at most
four minutes. An idle terminal adds no beats or checkpoints to the file.
A live recording can have a `.tail` file while its chunk is open and a
`.closing` file while that chunk is being compressed. The optional
`.runs` index holds process lifetimes. It contains no terminal content.

The terminal view reflows soft-wrapped rows. Full-screen applications
retain their recorded geometry. An attached prompt moves out of
view when you scroll back. Color inputs are
mapped to the 256-color palette.

```sh
cargo run --release --example th -- rec session.th6 -- /bin/sh
cargo run --release --example th -- play session.th6
cargo run --release --example th6_text -- session.th6 12.5
cargo run --release --example th6_text -- session.th6 --when "build finished"
```

## Record a terminal

`examples/threc` records a terminal session and saves it as one HTML
page. The page plays in a browser with no server and no other file.

```sh
cargo run --release --example threc                         # your shell
cargo run --release --example threc -- -o demo.html -- htop # one command
```

The recording ends when the command ends. `threc` uses recording
format 6. See [pinotcord-spec.md](../../docs/pinotcord-spec.md) for the chunk format and mouse layer.

## Export an offline HTML player

See the [player guide](PLAYER.md) for controls, chapter assembly,
interactive history, display geometry, scripting and test coverage.

Run the exporter directly from this checkout. The result plays offline
and needs no Backmux installation.

```sh
cargo run --locked --release --example th -- export session.th6 -o player.html --views all
cargo run --locked --release --example th -- export session.th6 -o small.html --views terminal --no-filter --no-pointer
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
See [PLAYER.md](PLAYER.md) for masks and camera ranges.

## Chapters and programmable controls

```sh
th export intro.th6 --chapter "Introduction" --clip demo.th6 --chapter "Walkthrough" \
  --views terminal,lcd,studio --no-crt -o tour.html
```

Each chapter uses its own screen beats for reflow and search.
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
