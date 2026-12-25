# Pinot recording and playback in this branch

The file names, flag values and offsets below document the working encoder.
The recording format differs from earlier PINOT002 archives. The archive
version field is 7 (`PINOT002` v7, `PNCH007`, `PNSTRM02`). Readers reject
other PINOT002 versions. Preserve the original files when testing this branch.

## Storage

The run index pairs the process lifetime with a launch directory under
`<id>.pinot/<start_ns_hex>/`. Standalone recording uses the directory
passed to `pinotcord record -o`. Within the directory, each file is
`<ordinal>_<elapsed_ns_hex>`. Ordinals start at zero. Elapsed time uses the
monotonic clock and names the first changed beat, including any preceding
silence. Crossing a 3,840-beat (4-minute) mark rotates only once the open file
reaches at least 64 KiB (`MIN_ROTATE_BYTES`), allowing quiet multi-window spans
to coalesce into one file while idle intervals write zero bytes and zero files.
Within a window, a file splits after a whole beat at 256 KiB before beat 3,360,
or above 288 KiB (+32 KiB grace) in beats 3,360..3,840.

The header uses little-endian integers.

| Byte offset | Bytes | Field |
|---|---:|---|
| 0 | 7 | PNCH007 |
| 7 | 1 | Flags (`0x01 = FLAG_KF_NEWCOMERS` length-prefixed newcomer list follows header) |
| 8 | 2 | Initial rows |
| 10 | 2 | Initial columns |
| 12 | 2 | Inherited rows |
| 14 | 2 | Active `thalt` slot (`u16 LE`) |
| 16 | 8 | Session start in ns |
| 24 | 8 | First change in ns relative to session start |
| 32 | 8 | Window number |
| 40 | 4 | File ordinal |
| 44 | 4 | File ordinal containing the opening full base |

Each unsigned varint length encloses a beat offset from file start, a
length-prefixed PNUN addition, a count of length-prefixed link additions
and a beat record. A zero length introduces the end bitmap. The final six
bytes give the bitmap length as u16 followed by PNBM. Bit `k` in PNBM marks
whether recorded frame ordinal `k` in this file is a full keyframe (costing 0
bits across multi-hour silent gaps). An interrupted tail exposes the last
complete record. Use `pinotcord repair DIR` on a stopped recording.
The exclusive directory lock prevents repair while a writer is active.

When a 4-minute chunk (`index > 0`) opens on a differential (`< 50%`, no full
keyframe), the writer emits a non-resetting recovery snapshot into a 1-hour
concatenated Zstd sidecar (`sidecar_<hour>.zst`, `SIDECAR_HOUR_BEATS = 57_600`)
without resetting the running glyph array, rotating to the next sidecar file
every hour of monotonic time.

Gap repair writes a `.ekey` next to the preceding file and a `.skey` next
to the following file when those pictures can be reconstructed, padding any
missing `PNLG` lines with truncated stubs and `PNUN` byte offsets with valid
no-op entries so surviving records play across the gap as idle. Repair
preserves both neighboring files. A restored chunk takes precedence.

## Terminal transport

For remote terminal recordings the shim sends a session origin (u64 LE)
and a Pinot wire packet (`PNSTRM02`) in a SHIM_REC_PINOT record. `DN_WELCOME`
is 24 bytes carrying `active_thalt: u32 LE`; `KeyframeHeader` encodes
`active_thalt: varint`; `CTRL_HISTORY` is 14 bytes carrying `thalt_slot: u32 LE`;
`DN_HISTORY` prefixes `thalt_slot: u32 LE`; `DN_SIDECAR = 0x09` delivers the
active `sidecar_<hour>.zst` (`SpoolKind::SidecarZst = 4`) on remote connect;
and the holder pushes pre-switch `DN_HISTORY` slices before switching active
tracks. The source writes its own recording and the receiving relay constructs
its own index, full frames, differentials and inverse data from the received
transitions. SSH byte streams and login sessions still pass bytes directly.
Linked recording range reads use kind 4 with a u64 length per chunk. The shim
and relay need matching builds.

The writer uses ordinary file writes through the OS page cache. The
receiving shim relay checks durability at its batched acknowledgment
boundary and at the end of the session. An incomplete fragmented packet
blocks acknowledgment. A successful write alone does not prove durability.
No dedicated disk thread runs per recording.

A browser retains received transitions and the previous cursor, mode,
line and glyph information needed to step backwards locally. A resync
starts a new received interval. Targets outside the interval still need
the holder. The browser currently retains this history in memory.

## Pictures, glyphs and playback

The private damage offset moves across cells. Literal XOR uses ASCII codes
for printable characters. High bits select skip, repeat, style or extended
instructions. F0 carries a varint equal to the glyph XOR minus 128. The first 128
custom glyphs on a blank cell cost one index byte after F0. F1 skips a u16
distance (chained when exceeding 65,535). F2 emits orthogonal relative moves
(`Up`/`Down`/`Left`/`Right` only; `dir = hdr >> 6`, `lo = hdr & 0x3F`, optional
`u16 LE` when `lo == 63`) — there are no row-start or absolute `(row, col)`
jumps in the spatial plane, and `\r\n` is reserved strictly for logical
scrollback. F3 uses five low mask bits for foreground, background, attributes,
underline color and link. Three high bits select packed RGB for foreground,
background and underline. The style table (`0xE0..=0xEF`) uses 16 fixed slots
with round-robin overwrite (`slot 0 = default`, `next = 1`, no move-to-front
rotation on reuse). F4 rotates a scroll band and applies a residual. Reverse
applies the residual then the inverse rotation. FF ends a nonempty cell stream.
See `src/pinot/rle.rs` and `web/pinot_cells.js` for the matching decoders.

A separate cursor descriptor selects logical byte offset or spatial
coordinates. Spatial coordinates pack row above column in 7+9, 11+13 or
16+16 bits. The extra flag byte carries the domain and wrap state. The
compact closed-line record implies the default logical cursor. For a
logical cursor at byte zero, bit 5 distinguishes a carriage return on an
open line from the start of an unwritten line after a hard break.
This matters when later output has already closed that line in PNLG. Every
changed beat records a resting cursor independent of the damage offset.

The sender uses the previous picture for the live XOR using strictly two
`Screen` buffers (`spatial_curr` and `spatial_kf`). Full keyframes are the sole
barrier where the XOR chain stems from: promote a new full keyframe on initial,
resize, or alternate-screen barriers, or strictly when `2 * direct_rle > kf_rle`
(`> 50%`). Below `50%`, emit a Direct Differential Anchor (`!LIVE_STEP`,
`diff_from_kf` populated, `SpatialXor`/`SpatialRotate` stripped) when
`direct_rle < stream_since_last_diff` (or on frame 0 of a newly rotated chunk
file `index > 0` so every file depends only on `header.base`), resetting
`stream_since_last_diff` to zero. Palette color `255` is stored distinctly
(`1..=256`); literal 24-bit TrueColor starts at `TRUECOLOR_BASE = 257`.

Bit 7 (`SUBBEAT_RUN_FLAG = 0x80`) of `SubBeatEntry.subtick` marks a single
contiguous progressive cell run so initial intra-beat overstrikes (`a -> ab ->
abc`) cost one XOR payload instead of `N` per-cell packets while both Rust
(`subbeat.rs`) and JS (`web/pinot_cells.js::peelRun`) peel individual glyphs
(keeping wide lead+trail pairs atomic) in reverse sub-tick order.

The sparse phone example (`examples/pinot_rainbow.rs`) records one 82,735 B
inline-glyph keyframe and 52 live steps of 5 bytes each (260 live cell bytes).
With the `64 KiB` rotation floor and frame-ordinal `PNBM`, stored cell payloads
drop to **408 bytes**, `PNBM` bitmaps drop from 6,660 B to **8 bytes**, file
count drops from 14 to **2 files**, and total disk drops to **84,371 bytes**,
with 53 verified reverse seeks. On a real `59.45 MiB` `d169215d8be4` multi-resize
session (16 `ED 3` redumps), `PNCH006` disk usage drops from `23.64 MiB` across
117 files to **`4.30 MiB` across 8 files (`-81.8%`)**, and the Zstd `.pinot`
archive is **`864.5 KiB` (`70.4x` compression)** with `12,137` deduplicated
lines.

Full keyframes encode each distinct active non-ASCII glyph inline on first
occurrence via `0xF5` + bit-packed UTF-8 (2–4 B single codepoints use their
UTF-8 lead byte `0xC2..0xF4` with zero length overhead; multi-codepoint
clusters use `0x01..0xC1` length or `0x00 + varint`). Loading a full keyframe
populates `glyph #0, #1, ...` (`L_GLYPH = 96 + slot`) and writes integer
substitutes into memory, evicting dead glyphs at each keyframe barrier.
Post-keyframe newcomers append sequentially and are stored per full keyframe in
the optional `PNGL` archive section (and `FLAG_KF_NEWCOMERS` chunk header
prefix); zero-burst live storage promotions set `REPACK_GLYPHS` (`0x40`) with
`LIVE_STEP` (`0x80`). Clients connecting with `WANT_CATCHUP` (`0x10` /
`?catchup=1`) receive historical timed frames and fast-forward locally from the
start at `1024x` with `1/16s` `IdleSkip` before handing over interactive `LIVE`
control.

The player supports integer speed shifts from −7 through 10 in each
direction. IdleSkip operates in the original timeline. A seek into a
partial beat starts with the beat-end state and undoes later steps.
The ordinal resolves writes at a common tick. Input with no separate
timestamps can only provide order and interpolated timing.

A display clear (`ED 2`) holds existing spatial cells and diffs only changed
cells (keeping earlier scrollback). Every history clear (`CSI 3 J` / `ED 3`) is
a uniform reversible history-track boundary (no scroll floor), preserving
display cells while supporting primary-buffer `DECSTBM` partial-region pushes
above a reserved lower spatial area. Unbraced `CSI 3 J` reads (without
`?2026h..l`) accumulate provisionally as a 1D normalized fingerprint (controls
and whitespace collapsed to single spaces, up to half the primary buffer cell
capacity) across reads/beats before deciding whether to reuse a cached track
or branch. Live RAM retains up to 16 cached histories (`MAX_CACHED_HISTORIES = 16`)
with LRU eviction of 1D fingerprints while the recording preserves full
histories for lossless rewind. In-place primary-buffer rewrites without
`CSI 3 J` stay on the active scrollback track, drop stale concealed endings
going forward, and retain prior text + hidden endings in `PNUN` for exact
rewind. Switching emits self-inverse `BeatOp::ThaltSwitch` (`[0x09][varint(prev ^ next)]`,
2 B for indices `< 128`) and local `UndoEntry::ThaltSwitch` (`0x06`), with
optional `"PNTH"` persistence between `PNGL` and `PNIX` when alternate buffers
or concealed canonical tails exist.

Inside `BeatOp::LogicalReflow` (`0x08`) / `UndoEntry::LogicalReflow` (`0x05`),
unchanged lines and `StyleSpan`s skip via `0x80..=0xBF` / `0xF1` (`0 B` span
overhead), soft-wrap toggles use 1-byte `0x00..=0x7F`, repeated borders use
`0xC0..=0xDF` / `0xF4`, non-truncation middle edits use self-inverse `0xF2`
(`old_padded ^ new_padded`), known-tail narrow/wide truncations use `0xF3`
(`CONCEAL` / `REVEAL`, `0` text bytes sent), first-ever tail widenings use
`0xF5` (`CANONICAL_EXTEND`, concealing back to the longest learned suffix on
rewind with `0` duplicated text bytes), and `0xF6` (`OP_TAIL_META`, `hdr = 0`
drop / `hdr = 1` restore) records reversible tail-metadata drops on in-place
rewrites. The redundant double-stored `0xF0` reflow splice opcode is deleted
and rejected as corrupt. Compact `LineRecord` headers reserve bit `2` for
`LINE_HEAD_HAS_TAIL` (`LINE_HEAD_LEN_ESC = 31`, length shifted `<< 3`).
Multi-`thalt` Search indexes canonical longest text across all resident
`thalt` buffers. Raw-PTY (`ONLCR = 0`) bare `\n` followed by `CUB` (`ESC[nD`)
preserves column indentation.

### Measured 5-trace `pinot_cost` results (release, before compression)

| Trace | Raw VT | Baseline Stored | Current Stored | Baseline Full | Current Full | Encode CPU | Seek p50 / p99 | Max Ops | Errors |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `agy_build_demoscene.pnraw` | 122,959 B | 70,012 B | **52,694 B** | 39 | **19** | 18.10 ms | 7.3 us / 36.6 us | 30 | 0 |
| `claude_build_player.pnraw` | 82,390 B | 71,048 B | **34,880 B** | 11 | **4** | 20.11 ms | 8.0 us / 24.5 us | 49 | 0 |
| `codex_build_pong.pnraw` | 383,543 B | 212,836 B | **49,172 B** | 14 | **8** | 41.84 ms | 21.2 us / 59.6 us | 72 | 0 |
| `run_demoscene_80x23.pnraw` | 6,757,352 B | 986,376 B | **921,795 B** | 74 | **65** | 85.73 ms | 37.0 us / 112.1 us | 4 | 0 |
| `run_pong_80x23.pnraw` | 2,134,423 B | 16,791 B | **12,293 B** | 60 | **5** | 65.40 ms | 2.2 us / 4.0 us | 8 | 0 |
| **Total** | **9,480,667 B** | **1,357,063 B** | **1,070,834 B** | **198** | **101** | **231.18 ms** | — | — | **0** |

All 2,252 changed beats match `sequential == seek_beat` across cursor, mouse
mode, grid, and composed view. Aggregate stored size dropped **21.1%**
(4 agent+game traces: `370,687 B -> 149,039 B`, **-59.8%**), and full
keyframes dropped **49.0%** (`198 -> 101`). Encode CPU (`231.18 ms` vs
`228.64 ms` baseline) is dominated by `vte::Parser` over `8.89 MB` of dense
SGR in the two demoscene/pong traces (`151.13 ms` combined).

All players and scrollback buffers are aligned to this format: Rust
`PinotPlayer` (`player_seek.rs`, `player_step.rs`, `subbeat.rs`), native FFI
`Native` (`ffi_rec/native.rs`, re-seeking on `undo_grew` during tail refresh),
live primary scrollback (`LiveRows` in `backmux-app`), Web/HTML/live browser
player (`web/pinot_cells.js::peelRun`, `web/pinot_step.js`,
`web/pinot_reader.js`), Backmux web cord merger (`cord_history.rs`), and
`backmux export` (`export.rs`).

## Verification and limits

Run `cargo run --release --example pinot_cost -- TRACE.pnraw` separately
for each recording. This measures stored archive bytes before compression,
process CPU for encode and decode, process peak RSS and 2048 random
in-memory seeks to active beats. Verification afterwards compares each
sequential picture with its direct seek. Both paths share the VT parser.

Opening a directory currently materializes the archive. Direct seek bounds
apply after opening it. Gap repair needs a surviving base and enough
logical and undo history to prove the boundary pictures. A missing
dependency can make a later run of pictures unreadable. Preserve the
original chunks for recovery. The active grid may reference more than
256 distinct glyphs. The bounded scorer covers the first 256 entries.

## Integration status

The native C broker forwards masked output to a Rust observer. The C
broker and mux still maintain separate live terminal screens. The remote
shim uses Rust for the VT state and the C adapter owns the PTY. The
receiver renders ANSI for the local proxy. The separate web cord route
still transmits spool data as well as live frames. The single Rust PTY
owner and a common transport across these paths remain unfinished.
Earlier Format 6 reader and shim receiver code remains. The isolated
capture check verifies the absence of a parallel Format 6 file.

The recorder uses a working picture and a reversible comparison grid.
The VT has its own editable interval. A new primary console needs no
spatial cells. A backward edit materializes the affected area. During a
normal handoff the VT bounds comparisons by the candidate cell offsets.
A scroll, resize or mode change can invalidate that bound. A partial ED0
inside the widget leaves its height unchanged. Resize repaint matching
starts at the seam and compares up to three unwrapped transcript lines
using FNV-1a and exact equality. A hard line feed before the clear ends
the resize interval. A spinner character or soft wrap keeps it open.

There are still exceptions to append-only history. A previously published
open line may be withdrawn when editing starts. Addressed edits and
explicit history deletion can generate PNUN. Initial overstrike sequences
can still emit separate sub-beat entries for individual glyphs. The
native reader indexes new frames incrementally after initial open.

Full replay of a gap from only a future keyframe and reconstruction of
missing logical or undo entries remain unsupported. The current mouse
checks establish discrete report order. They do not verify full curve
interpolation.

The manager can export an entire selected launch. Its Pinot HTML path
rejects partial ranges and multiple chapters. Search and default exports
use the latest launch. The five fixture measurements do not establish
interactive latency on a busy native console.

The playback control has 37 positions. Position 19 pauses. Distance
from center 1 through 18 selects bit shifts −7 through +10 with direction
set by the side of center. IdleSkip offers 1/16, 1/8, 1/4, 1/2, 1, 2,
4, 8 and 15 seconds, plus Off. If the gap exceeds the setting, playback
skips the entire gap in either direction.
