# Terminal history

New captures follow the [version 5 amendment](PINOT5.md). Earlier Format 6
and Pinot archive sections below describe the history of the design.

A recording is one sequence of changes to a terminal. The live viewer,
scrollback, search, reverse player and exports use that sequence. Process
start and exit times identify runs. They carry no screen or line content.

## Time and drawing

A beat is 62,500,000 ns. There are 16 beats per second. Capture changes in
order inside each beat. A read boundary has no visual meaning. Discard
unchanged writes. Keep the intermediate B in A → B → A, even within one
beat. Appending ! to HELLO records just the addition and any pen or cursor
changes it needs. A synchronized update or complete redraw can present
several moves as one change. Pause at the selected change.

Silence occupies no bytes. During idle time, emit no beat, checkpoint,
cursor blink, frame or keepalive. On the next change advance by the elapsed
beats. Playback can use the run end or the time the viewer opened a live
run to display trailing silence without modifying the recording.

Each screen has byte planes for glyphs, foreground, background, attributes,
underline colour and links. Allocate a plane on its first nonzero value.
Use additional byte banks only where a larger identifier or flags require
them. Map colour to the 256-colour palette before comparison. Zero denotes
the default colour and codes 1 through 256 denote the palette entries.
Keep UTF-8 strings in the glyph table. Empty is 0, printable ASCII is 1–95,
and definitions start at 96.

Between checkpoints, the pen holds layer XOR differences. A glyph applies
the differences to the cell and advances the cursor. Applying the same XOR
again recovers the preceding cell. To step backward, reverse the operations
in order, restoring displaced rows and prior cursor and screen state from
playback memory. Periodic overwrites may encode a repeated cycle if every
step remains recoverable. Preserve a distinct first transition separately.

## Presentation

- Primary text has one scrollback. Join soft continuations at the display
  width, keep hard breaks and keep double-width glyphs together.
- A fixed application, including an alternate screen, keeps its recorded
  geometry. Seeking changes the whole screen. The wheel cannot scroll
  individual rectangles.
- A hybrid such as Gemini has primary text and a bottom input area. Keep
  displaced output above the input area in history. The input area belongs
  to the live view and moves out of sight when the reader scrolls back.

Use actual terminal movement. Rows displaced upward from the top edge
enter history in order. Interior movement changes only the grid. Locate
rows by beat and move, using the byte position within a grouped change.
Recover any hidden prefix from the frame before a resize and release the
reference when the content is visible again. Derive references on demand.

Backmux metadata starts with NUL BM6T and a flags byte. Bits 0, 1 and 2
indicate agent, mouse reporting and application boundary. Bits 3–4 specify
mouse mode. On the primary screen bit 6 selects hybrid text even with mouse
reporting. Otherwise bit 5 selects text when mouse reporting is off.
Without this metadata the primary screen defaults to text. Bit 7 introduces
a u16 byte count and continuation mask. Bit r modulo 8 in byte floor(r/8)
joins row r to the next. Missing bits are zero. The UTF-8 title follows.
BM6A and a u16 row count start application history and identify inherited
rows to skip.

## Moves

Integers in moves use variable-length base 128, with zigzag for signed
values. Fixed-width fields are little endian. The checkpoint resets the pen.

| Byte | Operation |
| --- | --- |
| 0–223 | Apply the selected page's glyph delta |
| 224, 225 | Advance one beat or a count of beats |
| 226, 227 | Move by signed row and column offsets or start the next row |
| 228–232 | Set a layer delta |
| 233, 247 | Move full rows between top and bottom by a signed count, positive up. 247 includes a soft-wrap mask |
| 234 | Repeat the last glyph delta |
| 235, 236, 237 | Select a page, use an explicit glyph number, or define a length-prefixed glyph |
| 238, 239, 240 | Resize to rows and columns, set cursor flags, or ring the bell |
| 241, 242 | Select primary or alternate screen, or set length-prefixed metadata |
| 243, 244 | End the checkpoint interval, or delimit a grouped change with a matching 244 |
| 248, 249 | Mouse event block, or enable XOR before cell changes |

## Storage

A .th6 file starts with THREC006 and a u64 start time in nanoseconds.
Each THK6 chunk covers up to 3,840 beats and may close earlier for dense
output. Its 32-byte header gives the magic, u64 start and base times,
u8 base slot, u16 checkpoint map, u32 expanded length, u8 codec (0 plain,
1 Zstandard) and u32 stored length. Limit both lengths to 64 MiB.
A full checkpoint uses map 1 and base slot 255. A difference uses map 0
and slot 0 of a named full checkpoint. A seek needs at most that one base.

The body holds the checkpoint and moves. The trailer holds the glyph count
and length-prefixed definitions, checkpoint count 1 with bit 7 indicating
packed overwrites, u32 checkpoint offset and u32 trailer length excluding
the length itself. THIX indexes closed chunks. THT6 identifies the open
tail. Compression is optional and uses a window of at most 1 MiB.

The .runs file starts with THRUN006 and lists process lifetimes.
Each entry has a u16 length, that many bytes of tag and payload, and a
CRC32C of those bytes. Tag 1 starts a run and tag 2 ends it. Recover up
to the last complete entry after interruption. Reject incompatible files.

A full Backmux archive export appends the run records, options and a
THBIN006 trailer to the indexed recording. The raw output log is separate.
For a log viewer jump, th_search_log_line searches for matching text
within one beat of the log time inside the selected run. Without a match
the viewer uses the original timestamp.

## Two-way transport

An optional THSTRM06 greeting precedes T6 packets. Buffer partial packets.
Limit stored and expanded packet payloads to 16 MiB each. Send a checkpoint,
glyphs, pen including XOR mode (bootstrap flag bit 3), and stream position
on attachment. Send subsequent changes once. Apply the last unsent suffix
before sealing, including immediately before End. A late receiver can
materialize its first checkpoint from the supplied base. Save the same
moves locally. A clip includes the starting view and only the selected
changes and required glyphs.

The return channel carries key events, raw input, paste, mouse events and
resizes. Read-only viewers send no control input. Wait for input readiness,
a pending change deadline or exit.

## Verification

The byte tests in tests/beat_capture.rs check ordered XOR and read splits.
The compact recording tests cover raw sizes before compression and the
limits on decompression. In the 1,536-step spinner check a sealed chunk
occupied 146 bytes before compression. The two-terminal test in
tests/stream_pty.py checks idle silence, UTF-8 keys, mouse input, resize,
exit and matching saved recordings.

## Amendments

### 2026-12-21 — `decompress_zstd` and optional `player` feature

- Exposed `th::decompress_zstd(frame, expected_len)` so host applications
  (such as Backmux's hybrid font pack) reuse `libth`'s existing bounded
  Zstandard decoder without adding a duplicate codec dependency.
- Added the `player` Cargo feature (enabled in `default` alongside
  `log-filter`). Building with `--no-default-features` skips compressing and
  embedding the browser HTML/JS/CSS player bundles while preserving all C ABI
  `th_play_export_html*` symbols, which return `Error::Unsupported` (`-4`).
  Slim recorder-only builds (`log-filter` and `player` disabled) keep full
  Format 6 capture, replay, and two-way stream compatibility.

### 2026-12-21 — Pinot (`PINOT001` / `PNK1` / `PNSTRM01`) and standalone `pinotcord`

- Added `th::pinot` and standalone `[[bin]] pinotcord` implementing the Pinot
  engine alongside the existing Format 6 (`th_rec_*`) C ABI without changing
  `FILE_VERSION` or breaking Format 6 tests/exports.
- Implements: 16 Hz fixed-point clock (`(beat << 6) | sub_tick`, `1/128x..=1024x`),
  6 lazy byte-plane layers, `<= 255` palette (folding xterm `255` `#eeeeee` -> `254`)
  with lazy 24-bit TrueColor (`256 + rgb`), aged-frequency seniority glyph table
  with `< 128` downward compaction gated on `has_evictable_above_senior` and
  Plane 1 reclamation, drain-before-diff 100%-dense 8-bit
  forward-jump/literal/repeat bytecode (`200` zeros = `[0x7F, 0x48]`),
  Hybrid-Composer (`footer_rows = N`) split-zone scrolling, multi-scroll
  coalescing (`scrolls: Vec<ScrollSlice>`) with reversible `unshift_patch`,
  persisted `PNSB` compressed scrollback section with 20 B `PNIX` trailer
  (`scrollback_offset: u64 | index_offset: u64 | "PNIX"`),
  `O(1)`/`O(log blocks)` `PNIX` + bitmap seek touching only the active Tier-0
  keyframe block and target anchor block(s) with zero `BeatRecord` clones
  (`1 K + 1 A + <= 8` beat XORs, `90%` promotion, optional `HAS_ANCHOR_PREV`),
  trajectory-inversion corridor-Bézier mouse, `PNSTRM01` bidirectional PTY wire
  protocol (9 B handshake, `0x01..=0x05`, `0x20..=0x22`, 8 B `0x30`,
  `0x40..=0x46`) with canonical `BeatRecord` `DN_FRAME` across live/bootstrap/seek,
  bounded 64 KiB `POLLOUT` input ring, zero-RTT local VT query responder,
  zero-Tokio `--web <[addr:]port>` HTTP/1.1 + RFC 6455 WebSocket server inside
  `run_holder`'s single `poll` loop, `HolderHooks` trait, real
  `web/pinot_reader.js` + WebGL `.html` / `ffmpeg` `.mp4` / `PINBIN01`
  (`--cat`/`--search`) exports, `pinotcord attach`, and hidden `<textarea>` IME +
  `● LIVE` playhead split in `web/live.js`.
- Standalone release binary (`target/release/pinotcord`, `arm64` macOS):
  **920,816 bytes** (`full`, 899.2 KiB) / **788,560 bytes** (`slim`
  `--no-default-features`, 770.1 KiB).
- Measured `examples/pinot_bench.rs` (40×120, including persisted `PNSB` scrollback):
  - `idle_blink_64beats`: PTY 385 B -> stored 221 B -> Zstd 172 B (2.24×)
  - `scroll_200_lines`: PTY 6,890 B -> stored 30,480 B -> Zstd 4,014 B (1.72×)
  - `fake_damage_100beats`: PTY 11,495 B -> stored 1,128 B -> Zstd 435 B (26.43×)
  - `hybrid_composer_60b`: PTY 3,345 B -> stored 6,334 B -> Zstd 1,003 B (3.33×)

### 2026-12-21 — Persistent `PNK1`/`PNSB` spool, `--stdio` cord & anti-orphan reap (`BM-30`)

- Added `th::pinot::spool::SpoolDir` (`meta.bin`, monotonic `ack.offset`,
  atomic `0600` `c_<offset:016x>_<kind>.bin` chunks for `PNK1` blocks and
  `PNSB` scrollback) with crash/reboot recovery, `pending_since`,
  `store_at` (controller idempotent durable sink), `ack_durable` pruning only
  `<= confirmed_offset`, and `assemble_archive`.
- Extended `PNSTRM01` (`src/pinot/wire.rs`):
  - `0x06` `DN_SPOOL_CHUNK` (`offset: u64 LE | kind: u8 | data`)
  - `0x47` `CTRL_SPOOL_ACK` (`confirmed_offset: u64 LE`, requires `ROLE_CONTROL`)
  - `0x48` `CTRL_TOMBSTONE_REAP` (`reason: u8`, requires `ROLE_CONTROL`)
- Extended `HolderConfig` / `holder_loop.rs` / `pinotcord record` with
  `--stdio` (pre-handshaked `ROLE_CONTROL` stdin/stdout cord), `--spool-dir`,
  `--orphan-ttl <ms>`, optional `wake_fd` hook wakeup, `0600` Unix listener
  permissions before `HolderReady`, and exit-flush before socket unlink.

### 2026-12-21 — Pinot inline redraws and reversible row rotation (BM-5)

The eight-byte magic remains `PINOT002`. The archive version at offset 8
is now **3** because older decoders cannot interpret opcode `0x15`.
Rust and JavaScript readers reject every other version before reading
sections. Format 6 and the live transport are unchanged.

Inline cursor-up redraws starting at row zero use the full terminal height
from entry through synchronization. Growing the region with each newly
touched row previously forced repeated `SpatialResize` keyframes and PNUN
snapshots. This sizing rule does not set the pinned-bottom flag. Unpinned
regions starting below row zero still end at the last touched row.
Equal-width synchronization copies contiguous plane slices, retaining
implicit zeros and avoiding per-cell unpacking across the full height.

On ordinary same-size delta beats, `SpatialRotate` (`0x15`) encodes
`top`, `bot`, ZigZag `k` and residual byte length as unsigned varints,
followed by that many bytes of `SpatialXor` payload. Row indices are u16
and zero-based with `top < bot < grid.rows`. Rotate all planes together
within the inclusive interval by signed i16 `k` modulo the interval height.
Positive values move rows up, negative values move them down, and rows
leaving one end wrap to the other. Then apply the residual XOR to the
grid. An empty residual is a no-op. Reverse playback applies the XOR first
and rotates by `-k`, so this operation needs no PNUN snapshot. The encoder
keeps ordinary XOR unless rotation saves more than 24 payload bytes.

On the five locked real traces (`pinot_real_target --json`, aarch64),
compared with 05c88a7, agy stored bytes fell from 199,480 to 61,578
(122,959 VT), PNK2 from 153,738 to 58,466, PNUN from 42,630 to zero
and zstd from 33,367 to 20,652. Total stored bytes fell from 1,091,259
to 852,325 and zstd from 631,219 to 600,076. Median encode CPU over three trials measured
568.59 ms versus the 2,320.01 ms baseline and 2,465.25 ms at 56bd6db
before the plane copy change. Decode measured 23.34 ms versus 22.78 ms.

### 2026-12-21 — Pinot playback and seek costs (BM-8)

`PinotPlayer::from_archive` initializes a private cache of dense XOR planes.
A player retains up to 2 MiB of encoded and decoded plane bytes plus index
metadata for up to 1,024 entries. Reuse requires an exact payload match and
the same cell count. The cache avoids repeated RLE work during seeks.
Playback defers glyph indexing until text lookup or replacement and copies
visible plane ranges during composition. The archive format, rendered
screen and C interface are unchanged.

On the five locked Pi traces, one run at `e086136` versus the median of
three optimized runs measured decode CPU at 22.86 → 11.35 ms, seek p50/p99
at 24.50/387.91 → 10.50/131.25 µs and peak RSS at 22,024 → 23,500 KiB.
For `run_demoscene_80x23`, seek p50/p99 went from 131.83/387.91 to
26.83/131.25 µs. Stored and Zstd totals stayed at 1,081,951 and 628,960
bytes respectively. Encode CPU measured 2,249.46 → 2,316.36 ms.

### 2026-12-21 — Dense TrueColor checkpoints (BM-7)

PINOT002 keeps the existing PNK2 grammar and independent RFC 8878 frames.
Temporal XOR can hide repeated gradients from Zstd. On an ordinary spatial
beat with no resize, logical operations or subbeats, the recorder may use
a full keyframe when the grid has at least 256 cells, a third foreground
or background plane, and an encoded delta of at least two bytes per cell.
The trial snapshot must fit within 125% of the delta before glyph compaction.
These checkpoints use normal keyframe seek and glyph epoch semantics.

By default a PNK2 block of at least 256 KiB with at least half its active
records keyed uses Zstd level 18. Other sections retain level 12. Explicit
levels still override both. The existing thread-local compressor and bounded
window allow matches across snapshots inside the block. No seed or previous
section is required for ordinary Zstd playback in fzstd.

On the five SHA-verified real captures (aarch64, e086136 single run to
three-run median), stored bytes fell from 1,081,951 to 1,041,882 and Zstd
from 628,960 to 491,216, including 521,765 to 384,021 on the demoscene.
Encode CPU went from 2,308.74 to 2,262.60 ms, decode from 21.97 to 24.17 ms,
p99 seek from 393.74 to 215.25 µs and peak RSS from 22,024 to 25,048 KiB.

### Amendment — Pinot playback across beats and glyph epochs

- The selected beat's tail byte count limits logical line `logical_head - 1`
  during composition and resize, even when the archived line later ends
  with a hard newline. This prevents future text from appearing early.
- Anchor grids already include spatial changes. Restore the latest cursor
  and mouse mode through the selected beat separately so a direct seek
  agrees with sequential playback without repeating XOR operations.
- The 64 previous glyph tables retain any epoch used by the primary,
  alternate or saved primary screen. Evict the oldest unreferenced table
  because a reused glyph ID can otherwise change a frozen screen.
- Reversing a resize keyframe seeks to the preceding beat to recover its
  dictionary and input state together. A raw record applied without moving
  the playhead may require scanning blocks for its unique resize undo offset.
  Ordinary delta reversal is unchanged. No archive bytes or version change.
- On the five locked captures, the local baseline and median of three
  subsequent runs both produced 1,081,951 Stored and 628,960 Zstd bytes.
  Encode/decode CPU changed from 2,304.66/22.69 to 2,338.47/22.79 ms and
  seek p50/p99 from 25.38/391.70 to 26.25/386.45 µs. The benchmark does
  not isolate reverse resize latency.

## Amendment BM-9 — PINOT002 console appends and sparse time

Use the existing PINOT002 layout. Group adjacent new lines within one beat
into one LOGICAL_ADVANCE(count), carrying the byte length of an open last
line. Keep a preceding LOGICAL_TAIL_ADVANCE for growth of the previous
tail. A forward-only keyframe already gives the resulting head, tail and
mouse mode. Retain advances needed to reverse a resize. Live frames still
carry the text. Archive blocks reference PNLG so the recorder need not keep
a second copy of each append. Clamp replay to the tail length at the
playhead even if the finished PNLG line has a hard break.

Compute ticks from the origin as floor(elapsed_ns × 1024 / 1,000,000,000)
with a widened product. A silent boundary can defer a scheduled anchor to
the next change. It emits no record and starts no block. Seek by sparse
block predecessor and retain the requested playhead during gaps. An hour
of silence between two writes leaves two active beats and two blocks.

### scroll_200_lines byte accounting

The benchmark supplies 6,490 text bytes and 400 CR/LF bytes on 200
distinct beats. Preserving their individual times requires 200 records.
Stored measurements from the 40 × 120 benchmark follow.

| Serialized component | e086136 bytes | BM-9 bytes |
| --- | ---: | ---: |
| File header and block codec/lengths | 22 + 9 | 22 + 9 |
| PNK2 header, offset width and offsets, bitmaps | 20 + 401 + 60 | 20 + 401 + 60 |
| Record flags and operation counts | 400 | 400 |
| Keyframe fields including glyph snapshot and mouse mode | 16 | 15 |
| Twelve anchor headers | 125 | 125 |
| LOGICAL_ADVANCE operations | 400 | 398 |
| Initial cursor operation | 3 | 3 |
| Spatial payload | 0 | 0 |
| PNLG envelope, arena metadata and sparse directory | 13 + 25 | 13 + 25 |
| PNLG line headers and text | 200 + 6,490 | 200 + 6,490 |
| PNUN envelope and undo payload | 13 + 0 | 13 + 0 |
| PNIX index and trailer | 28 + 28 | 28 + 28 |
| **Total Stored** | **8,253** | **8,250** |

PNK2 alone drops from 1,425 to 1,422 bytes. The baseline already had
zero per-line cursor, undo and spatial cost. The first keyframe saves
one duplicate mouse-mode byte and one two-byte advance.

On the five locked captures (9,480,667 VT bytes), single runs of
`pinot_real_target --json` on e086136 and BM-9 measured 1,081,951 →
1,075,428 Stored bytes and 628,960 → 626,696 Zstd bytes. Encode CPU was
2,316.34 → 2,309.16 ms, decode CPU 22.72 → 22.79 ms and seek p50/p99
26.25/389.08 → 25.37/385.00 µs. Timing differences include run noise.

### 2026-12-22 — Inline scroll detection

A match between repeated stationary rows does not establish upward movement.
At least one matching destination must have changed from its previous contents.
Explicit VT scrolls advance the comparison baseline when they move the rows
above the inline widget. This prevents counting the same displacement twice.
With three identical rows above a prompt, editing one character and repeating
the resulting prompt previously produced 3, 5, then 7 active lines. The same
input now retains 3 and emits no record on the unchanged final beat. No archive
layout, version, or C interface changes.

### 2026-12-22 — Relative inline capture and playback width

Console output is an ordered stream of unwrapped lines. Its length is
independent of the viewport. For primary inline redraws, track the greatest
upward reach from the active text tail during the update, including the
current row. Return movements within that update keep the earlier reach.
The VT emulator uses row coordinates to copy the affected cells. No absolute
top position is stored for an inline widget. Publish the preceding text
on that update, joining soft wraps, even before physical screen eviction.
An inline resize retains overlapping live cells. The program supplies
replacement text through its terminal output. Explicit scroll margins retain their pinned behavior.

Hybrid playback fixes the column count at the recorded width. It uses the
available viewing height. Alternate-screen playback fixes both dimensions.
Pure console text wraps at the requested width. The lower-level fixed-cell
viewport still supports clipping. For legacy Format 6 browser exports, agent
and hybrid frames retain recorded columns because the stream lacks an
inline extent. This cannot reconstruct an absent widget history.

A five-picture Stored probe on a 14 by 12 terminal wrote two lines following
ED2 and home, drew input and status then moved up one row, erased below
and wrote a short prompt, entered the alternate screen and returned.
Previously all five pictures used 14 spatial rows and the logical stream
was empty. They now use 1, 2, 1, 14 and 1 rows. Both transcript lines are
in history at the second picture. The archive increased from 418 to 448
bytes with the additional logical records and reversible geometry changes.
No wire format, file version or C interface change.


### Amendment — Inline terminal redraw after a resize

The application receives both terminal dimensions and can rebuild the
primary terminal history. Playback uses the new width for wrapping.
Recorded history never populates live terminal cells. The first console
row for comparison is immediately above the active spatial rows, even
when unused screen space remains below the prompt.

After an inline resize followed by ED2 and ED3, process the redraw in the
emulator and preserve the previous unwrapped transcript. For comparison,
wrap the recorded tail at the new width. Search upward from the widget for
the nearest three consecutive matching rows. Verify text after FNV-1a.
Join soft wraps below that match and append the new output once. Without
a three-row match, preserve the existing transcript during the repaint.
This can miss concurrent new output if the overlap is too short. Ordinary
ED3 still clears history. No archive layout or wire change.

A 100-line fixture resized from 20 to 12 columns retained 100 lines through
a screen repaint and a full replay, then 101 after new output. Repeating
the same replay produced no additional beat. With three synthetic prior
lines and a four-row widget, five captured redraw passes at 252 and 77
columns produced zero appended lines. This checks suppression without a
matching tail. The fixture separately exercises successful matching.

### Amendment — Spatial cell offsets and cursor reversal

A terminal print advances according to width and wrap state even when
the existing glyph and style match. Erasing cells can leave the cursor
stationary. The spatial encoder has an independent position in each
plane. Skip equal cells and emit a jump only before a change. Omit an
unchanged suffix. The VT band comparison and the Rust recorder track
a half-open cell interval in changed_cells, replacing dirty_row_min
and dirty_row_max. The row-window API translates its bounds to cells.
The comparison can still read the whole band.

Direct forward playback retains the previous cursor for cursor updates
between checkpoints. Direct reversal restores it. Reverse anchor seeks
instead replay cursor destinations through the target beat before undoing
picture deltas. This requires no extra archive data or format change.

WSL2 release probe, median of three paired runs, 180 columns by 60 rows,
Stored codec, alternate screen with cyan box drawing. A 2-column right
and left movement repeated 20,000 times took 1.123 to 0.876 microseconds
per pass. Repainting the same grid and returning home 400 times took
559 to 329 microseconds per pass. Neither emitted another picture.
Alternating A and B at cell offset 10,613 and returning home 20,000 times
took 11.30 to 2.83 microseconds per pass. The two complete archives
matched byte for byte at 267,416 bytes. These timings include VT input
and beat commitment, excluding final serialization and screen rendering.

### Pinot archive v4 — reversible cursor and bidirectional playback

Writers emit PINOT002 version 4. Readers accept versions 2, 3 and 4.
Keyframes retain the absolute 0x12 cursor. For other beats, flag 0x40
places a varint after the optional mouse mode. Its value is the XOR of
the previous and current packed cursors. Bit 39 selects spatial, bits
32–38 hold flags, and the low 32 bits hold the logical byte offset or
(row << 16) | col. Zero is implicit. Applying the same XOR again restores
the prior cursor without a stack. Live peers must understand this header.

The 18 rates in each direction use shifts −7 through +10. PlaybackClock
retains fractions of a 1/1024-second tick across rate changes and pauses.
Nearby whole beats reuse the decoded picture where reversible. Discontinuities
and hyper-scrub use the sparse block index and checkpoints. To cover the
end of a recording or an unavailable reverse anchor, a recorder may keep
the ninth change as a direct anchor when sealing. It discards this candidate
if the next regular anchor is usable. The two checkpoint loads are counted
separately from the budget of eight picture changes. Metadata restoration
and undo processing are additional work.

WSL2 release probe on the 180×60 Stored box-drawing fixture above measured
268,578 bytes with v4 versus 267,416 with v3. Of 20,000 alternating edits
each produced one change, averaging 2.91 microseconds per edit. Across
1,000 backward steps from beat 23,000, adjacent playback took 74 microseconds
total and forced checkpoint seeks took 22.35 milliseconds. Both produced
the same sampled cell sum. These timings exclude composition and rendering.

### Format 6 spool filenames

A complete spool chunk uses `NAME.chunk-<elapsed_ns:016x>-<index>`.
Elapsed time is the chunk start minus the recording origin in nanoseconds.
A decimal sequence starts at zero per spool recording and increments once
per published file, independently of early closure or idle intervals.
This distinguishes file order from time. The suffix adds a hyphen and the
decimal digits of the index to the filename. Archive and wire bytes are unchanged.

### IdleSkip during automatic playback

The slider offers 1/16, 1/8, 1/4, 1/2, 1, 2, 4, 8, 15 seconds and Off.
Off preserves the original timing. Compare the distance between update beats.
Skip all intervening empty beats when that distance strictly exceeds the
threshold. Retain both active beats, including their sub-beat progression.
The same rule applies in reverse. Direct seeks keep original timestamps.
The native th_play_idle_target helper adjusts an automatic playback target
without adding any wire or archive bytes. Its optional per-chunk index uses
two bytes of element storage per active beat (up to 7,680 bytes per chunk).

### Pinot archive version 5 and terminal recording chunks

New recordings use the same row-major cell XOR stream in the holder, in the
shim spool and on disk. The grid stores flat cells in memory.
The run index records lifetimes. The full picture and each direct differential
include the resting cursor so that reverse seeking does not replay an input
sequence. The C interface adds chunk readers, playback shift selection and
th_capture_* for timed relay frames and batched ACKs. See [version 5](PINOT5.md) for the
byte layout, recovery boundaries and benchmark method.

On a synthetic 200x50 terminal, one phone grid + 52 letters at 1-min intervals
gave one 82,735 B inline-glyph (`0xF5`) keyframe, 408 B stored cell payloads
(260 B live), 8 B frame-ordinal `PNBM` bitmaps, and 84,371 B across 2 files
(`64 KiB` rotation floor; `256/288 KiB` split). Keyframes define active
non-ASCII glyphs inline (`0xF5`), evict dead glyphs, and store post-keyframe
newcomers in `PNGL` / `FLAG_KF_NEWCOMERS` (`REPACK_GLYPHS` on live promotions).
TrueColor (`>= 256`) preserves literal 24-bit RGB; `ED 3` emits self-inverse
`LogicalReflow` (`0x08`/`0x05`); `WANT_CATCHUP` streams history for `1024x` +
`1/16s` `IdleSkip` connect catch-up. See [PINOT5.md](PINOT5.md) for layouts.

### Pinot archive version 6 and `PNCH006` clean-slate bump

Archive version at header offset 8 is now **6** (`ARCHIVE_VERSION = 6`), and
recording chunk magic is now **`PNCH006`**. Writers emit only v6 / `PNCH006`,
and both Rust and JavaScript readers deterministically reject every other
version (including pre-reset v5 / `PNCH005` files). Added
`pinot::clean_log::clean_vt_bytes` to render raw VT byte streams into clean,
human-readable UTF-8 transcripts through `PinotVt` and `PinotRecorder`
(resolving `\r` spinner overwrites, backspaces, `CSI K`/`2J`, `ED 3` resize
redumps, bare-LF non-PTY ANSI logs, and `?1049h` alternate-screen frames).

### 2026-12-24 — Event-driven DEC Mode 2026 and header-skipping `ED 3` anchor

Synchronized output (`CSI ? 2026 h ... l`) is strictly event-driven with no
beat-timer cutoff: `PinotVt::on_beat_boundary` never forces an open `?2026h`
frame closed. Open `?2026h` groups release only on `?2026l`, `ESC c` (`RIS`),
resize / `?1049` barriers (via `resolve_before_barrier`), or EOF (`vt.finish`).
`HolderCore::needs_beat_timer()` returns `beat_dirty && !vt.sync_held()`, so
holder and relay loops disarm beat wakeups while a synchronized update is open
instead of polling at 60 Hz.

`find_scrollback_anchor` adds a bounded fallback (first 24 non-empty body
lines) when a width-responsive top banner changes layout across a resize (e.g.,
narrowing from 252 to 43 columns), splicing only the changed header in place
and keeping the existing conversation body anchored with `0xF1` skips rather
than duplicating scrollback lines. No archive format, version, or C ABI change.
