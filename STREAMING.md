# Format 6 Recording, Live Streaming Transport, and Unified Stream Architecture

Format 6 (`THK6`) extends `libth`'s spatial move stream (`THK5`) into both a multi-region archival recording format and a live, bidirectional terminal and compositor transport (`THSTRM06`). This document records the Format 6 edge cases uncovered during stress testing, the streaming and backchannel protocol, the full-compositor capture benchmarks, and the tradeoffs of unifying `.thst` logical history and `.th5` spatial moves into one stream.

---

## 1. Format 6 Recorder Completeness and Edge Cases Uncovered

The `examples/v6_stress` conformance suite exercises seven terminal layouts across 656 frames on an 80×24 grid:
1. Fixed AI CLI harness footer with dynamic prompt expansion (3 rows to 7 rows) and contraction (7 rows to 4 rows).
2. Fixed top status header with bottom scrolling output.
3. Left and right fixed sidebars framing a central scrolling viewport.
4. Two side-by-side panes scrolling at independent cadences (every frame vs every second frame).
5. Two vertically stacked regions separated by a fixed divider bar.
6. Bidirectional scroll reversal: both panes scroll backward through history, pause, and scroll forward again before continuing new output.
7. Rapid single-cell spinner updates interleaved with multi-pane redraws.

Testing uncovered four edge cases that required fixes in `libth` and `backmux`:

1. **Sub-width motion candidate scoring (`src/rec/motion_rect/band.rs`)**: Full-width `OP_SCROLL` clears vacated rows to empty cells, so full-width motion search subtracts a penalty when incoming rows share a long prefix with the rows already in place. Sub-width `\0BM6R` markers do not execute `OP_SCROLL` and never clear cells outside their column band. Applying the full-width vacated-row penalty to sub-width bands caused motion search to miss valid 9-row pane scrolls whenever consecutive lines differed in only two digits. Restricting vacated-row clear gain to full-width spans restored sub-rectangle scroll inference across all split-pane layouts.
2. **Dynamic-footer region continuity and phantom downward regions (`src/rec/regions.rs`, `web/history.js`)**: When a bottom prompt contracts downward by 3 rows (`k = -3`), `MotionStage` detects the downward shift of the footer block. Previously, `Regions::select` allocated a new `id = 0` region with zero historical rows for that downward move, which then overlapped the rows above it and prevented `find_resizable_zero_id` from growing the main `0..=16` scrolling region back to `0..=19`. Ignoring untracked downward-only moves (`id = 0, action = 0, k < 0`) when no matching region exists preserves dynamic-footer scrollback continuity in both Rust and JavaScript.
3. **Un-bracketed multi-row TUI redraw batching (`backmux/src/console/record_feed.c`, `record_moves.c`)**: Applications that redraw split panes without DECSET `?2026` synchronized-update brackets emit cursor jumps (`CSI H`) between row writes inside a single PTY read. Splitting changes on `HfABdr` flushed each row separately and prevented `MotionStage` from seeing whole-pane motion. Staging disjoint row writes within one spatial PTY read into one `th_rec_change_begin..end` batch—while flushing immediately whenever a write overwrites an already-dirty cell in the current batch—preserves every frame of coalesced single-cell spinners while allowing `MotionStage` to infer `\0BM6R` regional scrolls on un-bracketed split panes.
4. **Seeded Zstandard dictionary crash recovery (`src/rec/save.rs`)**: Closed chunks after the first chunk in a `.th5` file use Codec 2 (`SEEDED`), compressed with the first chunk's raw payload as a Zstandard dictionary. `FileRecorder::recover` now loads chunk 0's raw bytes before re-sealing `.closing` or recovered tail chunks so crash recovery never fails on multi-chunk Format 6 files.

---

## 2. Format 6 as a Transport-Agnostic Live Stream and Input Backchannel

Format 6 needs no separate screen-scraping protocol to act as a live terminal transport. The recorder's open `.tail` buffer is already an append-only stream of delta moves (`OP_MOVE`, `OP_SCROLL`, `OP_BITMAP_GS`, `OP_BLANK`, `OP_DEFINE`, `OP_EXTRA`) punctuated every 240 beats (15 seconds) by an `OP_SLICE` diff-keyframe and every 16 slices (4 minutes) by a sealed `THK6` chunk.

### Wire Framing (`THSTRM06` / `T6`)
- **Transport independence**: Runs unchanged over Unix domain sockets, TCP sockets, SSH channels, pipes, or WebSocket binary frames.
- **Packet header (12 bytes)**: `[b"T6"][tag: u8][flags: u8][len: u32 LE][crc32c: u32 LE][payload]`. Bit 0 of `flags` enables per-packet Zstandard compression when `raw_len >= 256` and compression reduces size.
- **Downstream packets (host to client)**:
  - `ServerHello (0x01)`: `origin_ns`, initial `(rows, cols)`, capability bitmask (`CAP_INPUT_KEYS`, `CAP_INPUT_MOUSE`, `CAP_RESIZE`, `CAP_LOGICAL_THST`, `CAP_COMPOSITOR`, `CAP_COMPOSITOR_NO_FX`), and session title.
  - `Bootstrap (0x02)`: Late-joiner snapshot containing the RLE-encoded current 6-layer `Frame`, the active full keyframe, all glyphs defined so far in the open chunk, and the `MoveWriter` pen state at `tail_offset`. A subscriber joining hours into a session renders the live screen immediately and resumes `TailDelta` decoding at `tail_offset`.
  - `TailDelta (0x03)`: Raw incremental bytes appended to `Recorder::tail().body` since the subscriber's last offset. Zero re-encoding occurs on the host regardless of subscriber count.
  - `ChunkSealed (0x04)`: Closed `THK6` chunk record, allowing any client (`th attach --save` or `StreamClient::enable_archive`) to write a byte-identical local `.th5` archive while watching.
  - `LogicalThst (0x05)`: Interleaved `.thst` logical line/call archive records for unified streaming.
  - `Pong (0x06)` and `End (0x07)`.
- **Upstream backchannel packets (client to host)**:
  - `ClientHello (0x81)`: Requests `Bootstrap`, declares `readonly` vs interactive control, and reports initial client dimensions.
  - `Input (0x82)`: Transport-agnostic `InputEvent`:
    - `Key { code, mods }`: Unicode characters, function keys `F1..F12`, navigation keys, and Shift/Alt/Ctrl modifiers.
    - `Mouse { kind, col, row, mods }`: Zero-based cell coordinates (`Press`, `Release`, `Drag`, `Move`, `WheelUp`, `WheelDown`, `WheelLeft`, `WheelRight`). In the web player (`web/player_crt.js` + `web/crt.js`), pointer coordinates pass through `crt.screenUv(nx, ny)` to invert both the monitor bezel inset and barrel curvature before computing `(col, row)`.
    - `Paste(Vec<u8>)`: Wrapped in `\x1b[200~..\x1b[201~` only when the target screen has bracketed paste active, stripping embedded `ESC` bytes.
    - `Resize { rows, cols }` and `Raw(Vec<u8>)`.
  - `Ping (0x83)`.

---

## 3. Full Compositor Capture in `backmux`: With vs Without Effects Overlay

`backmux` supports two compositor-wide Format 6 capture and streaming modes (`crates/backmux-app/src/comp_capture.rs`), driven directly from `Session::run`'s `poll(2)` loop with zero polling timers:

| Property | Mode B: GUI Without Effects (`GuiNoFx`) | Mode A: Whole Compositor With Effects (`WholeWithFx`) |
| :--- | :--- | :--- |
| Capture tap point | `bm_console_compose` after panes, borders, top/bottom bars, and modals render, **before** `mux_fx_apply_pane` / `mux_fx_apply_screen` | `bm_console_compose` **after** `mux_fx` overlays mutate cell glyphs and 24-bit RGB colors |
| CLI & keybinding | `--record-compositor`, `backmux config set record-compositor on`, or `Ctrl-Space R` | `--record-compositor-fx` or `Ctrl-Space R` (session-only) |
| Config persistence | Persisted (`on` / `off`) | **Never default-on; strictly rejected by `config set`** |
| Multi-pane benchmark (100×26, 2 panes × 30 lines + `ripple` FX) | **2,031 bytes** compressed (12,086 B raw), **39 `\0BM6R` regional scrolls**, **0 B/s** during idle FX | **157,594 bytes** compressed (271,247 B raw) in 0.8 s (**77.6× larger**) |

**Default-on assessment**: `GuiNoFx` (`record-compositor on`) writes zero bytes while panes are idle even when full-screen ANSI shaders animate on the user's display, and compresses multi-pane scrolling into ~2 KiB via `\0BM6R` sub-rectangle motion inference. It is efficient enough to enable by default whenever workspace-level replay is desired, whereas `WholeWithFx` must remain an explicit transient opt-in for capturing visual effects demos.

---

## 4. Unified Stream Format: Approach and Tradeoffs

Today `libth` stores logical reflowable history in `.thst` (content-addressed B-tree pages, logical lines, structured calls, run boundaries) and spatial 2D move history in `.th5` (`THK6` 4-minute Zstandard chunks with `ScrollIndex`). There are three concrete ways to combine them with the `InputEvent` backchannel:

| Dimension | 1. Split Files on Disk (`.thst` + `.th5`) | 2. Multiplexed Live Wire (`THSTRM06` + `TAG_LOGICAL_THST`) | 3. Unified Single-File Container (`.thu6`) |
| :--- | :--- | :--- | :--- |
| **Framing layout** | Two files sharing one monotonic nanosecond clock (`run_start_ns`) | Single `T6` packet stream interleaving `TailDelta`, `ChunkSealed`, `LogicalThst`, and `Input` | Append-only record log of `[kind][time_ns][crc32c][payload]` blocks with trailing composite index (`THUX`) |
| **Compression ratio** | Best: 4-min `.th5` chunks use Codec 2 seeded Zstd dictionaries across chunks without `.thst` B-tree nodes breaking dictionary locality | Matches split files: `ChunkSealed` carries full 4-min Zstd chunks; `LogicalThst` compresses independently | 4–12% worse if small logical and spatial records share one Zstd window; matches split files only if chunked into separate 4-min spatial blocks anyway |
| **Random-access seek** | Independent O(1) `THIX` chunk table for `.th5` and O(log N) B-tree root for `.thst` | Live tail + `Bootstrap` for instant mid-stream attach | Requires an indirection directory mapping logical page offsets to physical container spans |
| **Crash recovery** | Simple: `.thst` commits atomic journal checkpoints; `.th5` truncates to `kept_end()` and packs `.tail` | Stateless on wire; client `Receiver` commits sealed chunks | Must reconcile two commit cadences (per-transaction `.thst` commits vs 4-minute `.th5` chunk seals) in one file |
| **Selective export & redaction** | Trivial to ship `.th5` alone (`cat th rec.th5 > bin`) or drop `.th5` while keeping compact `.thst` logs | Server negotiates `CAP_LOGICAL_THST` per subscriber | Removing spatial screens or logical calls requires rewriting the entire container |

### Recommended Unified Approach
1. **On the wire (implemented in `rec::stream`)**: Use **`THSTRM06` multiplexed packets** (`TailDelta` + `ChunkSealed` + `LogicalThst` + upstream `Input`). One socket or WebSocket carries spatial screen moves, logical reflowable lines, and keyboard/mouse control on a single nanosecond timeline, while subscribers that only render screens ignore `TAG_LOGICAL_THST` and archivers demultiplex `ChunkSealed` and `LogicalThst` directly to disk without re-compression.
2. **For single-file distribution (implemented in `rec::bundle` and `rec::html`)**: Keep `.thst` and `.th5` separate during live recording so crash recovery and Codec 2 cross-chunk Zstandard dictionaries retain peak locality, then package `[.th5][optional .thst][options][THBIN006]` (for native standalone executables) or `data-th-chunk` + `data-th-lines` (for standalone HTML) at export time. If an archival single-file disk format is added later, store 4-minute `THK6` chunks as opaque superblocks inside `.thst`'s block allocator rather than interleaving per-beat move opcodes with logical line edits, preserving Codec 2 dictionary ratios and O(1) slice seeking.
