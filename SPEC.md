# Terminal History Library (`libth`) — Implementation Specification v1

This document specifies a standalone library and portable binary archive format (`THST0001`) for unlimited persistent scrollback, width-independent logical text reflow, historical viewport backfill, fake-damage suppression, reversible terminal state recording, bidirectional variable-rate VCR playback, and anchor-conditioned Zstandard compression.

It is designed for deterministic, byte-compatible implementation in **C11 or Rust**, with zero dependency on any specific multiplexer, terminal emulator, or event loop.

**Status:** Complete v1 implementation contract. All constants, record schemas, state machines, seek formulas, validation bounds, and public API types below are normative for version 1.

---

## 1. Purpose and Ownership

`libth` provides:

- **Logical history:** Unlimited, persistent text scrollback with 24-bit styles, indexed color themes, OSC 8 hyperlinks, partial-line revisions, and nanosecond timestamps.
- **Reflow and backfill:** Deterministic soft-wrap unwrapping, arbitrary-width reflow, and historical row backfill when a shell or console viewport grows.
- **Spatial recording:** Sixteen beats per second, sparse beat patches, and configurable keyframes. See A10 for the group format and seek bounds.
- **Fake-damage suppression:** Elimination of zero-effect/idempotent TUI redraws and transient blanking frames produced by modern CLI frameworks and AI coding agents.
- **Reversible mutations:** Compact fixed-size 33-byte cell XOR deltas, arbitrary-length replacements, and $O(\text{columns})$ vertical scroll primitives supporting exact forward and reverse stepping.
- **Compression:** Zstandard-compressed pages, with support for reading older beat components that use keyframe prefixes.
- **Atomic commits:** Append-only paged records protected by Castagnoli `CRC-32C` and copy-on-write B-tree indexes. See A11 for recovery and durability.
- **Exports:** Plain text, regenerated ANSI SGR/OSC 8 streams, timestamped logs, and rendered spatial snapshots.

The host application owns process lifecycles, pipes/PTYs, and VT escape-sequence emulation.

| Responsibility | Host (e.g., multiplexer, IDE, harness) | `libth` |
|---|:---:|:---:|
| Processes, PTYs, pipes, signals, attach clients | Yes | |
| VT escape parsing and live terminal emulation | Yes | |
| Detecting `tty-wanted` or mode transitions | Yes | |
| Choosing `LOGICAL` vs. `SPATIAL` spans | Yes | |
| Coalescing mutations per `read()` burst / `DECSET 2026` | Yes | |
| Stripping no-op changes and empty transactions | | Yes |
| Canonical state, piece-trees, and GOP construction | | Yes |
| Anchor-prefixed Zstandard compression and paging | | Yes |
| Copy-on-write B-tree indexing and crash recovery | | Yes |
| Historical reconstruction, reflow, and playback timing | | Yes |
| Exporting plain text, ANSI text, and snapshots | | Yes |
| Rendering the interactive UI / viewer | Yes | |

### 1.1 Separation of Transport and Representation

Each process execution (`RUN`) records its I/O transport:

- `0 = PIPE` (standard I/O pipes without a controlling terminal)
- `1 = PTY` (pseudo-terminal master/slave)

Each recording interval (`SPAN`) independently selects its historical representation:

- `0 = LOGICAL` (width-independent logical lines + formatting sidecars)
- `1 = SPATIAL` (terminal grids, configurable keyframes, and reversible beat patches)

Transport never dictates representation: a `PTY`-backed interactive shell may record in `LOGICAL` mode until an application enters the alternate screen (`?1049h`), at which point the host closes the `LOGICAL` span and opens a `SPATIAL` span within the same `RUN`. Conversely, a `PIPE`-backed process emitting ANSI cursor movements may be recorded in `SPATIAL` mode.

---

## 2. Fidelity Contract

“Lossless” in version 1 has the following exact meaning:

| Information | Preservation Guarantee |
|---|---|
| Logical text, styles, palettes, and OSC 8 hyperlinks | Exact |
| Logical-line revisions and their observed order | Exact |
| Net terminal state changes across each host capture flush | Exact |
| Transaction order within each `62.5 ms` beat | Exact |
| Canonical terminal state at all recorded beat boundaries | Exact |
| Idempotent / zero-effect repaints ("fake damage") | Intentionally suppressed |
| Sub-beat transaction timing inside a `62.5 ms` beat | Uniformly interpolated |
| Original raw VT escape-sequence byte spellings | Not retained |
| Individual presentation of intermediate mutations at $>1\times$ | Applied in order; display frames batched by refresh rate |

Spatial recording captures **post-emulation visible terminal state**, not raw PTY wire bytes. An anchor suffices to reconstruct display state and apply forward or reverse mutations; it is not a serialized VT parser state capable of resuming mid-escape-sequence byte streams.

### 2.1 Timing Quantization and Power-of-Two Acceleration

Distributing $N$ captured transactions across a `62.5 ms` beat preserves mutation order and approximates emission cadence without storing per-event timestamps.

At $4\times$ playback speed, one recorded beat occupies:

$$\frac{62.5\text{ ms}}{4} = 15.625\text{ ms}$$

This produces a native **64 beats/second** cadence. A 60 Hz display applies every recorded transaction in strict order while occasionally combining two beat updates into one display frame.

---

## 3. Session, Run, Span, and Time Model

### 3.1 Session

A session is a single archive identified by an opaque 128-bit `session_id`. It may span multiple sequential process runs (e.g., a pipe-backed run followed by a PTY relaunch).

### 3.2 Run

A `RUN` represents one process execution instance (`run_id` starting at `1`, increasing by `1`). It records `start_ns`, `end_ns` (`UINT64_MAX` while running), `transport`, `exit_kind`, `exit_value`, and an informational UTF-8 `terminal_model` string (e.g., `"xterm-256color"`).

### 3.3 Span

A `SPAN` represents a contiguous interval inside one `RUN` using a single representation (`LOGICAL` or `SPATIAL`, `span_id` starting at `1`, increasing by `1`). At most one span is active at any instant. Switching representations closes the current span at `T` and opens a new span at `start_ns >= T`.

### 3.4 Monotonic Timebase and Writer-Assigned Observation Ordinals

All timestamps (`time_ns`) are unsigned 64-bit nanoseconds on a host-supplied, nondecreasing monotonic timeline (`0 <= prev_time_ns <= time_ns < UINT64_MAX`; `UINT64_MAX` is reserved as the sentinel for active `end_ns`). Wall-clock epochs are presentation metadata owned by the host, not ordering keys.

`th_writer` internally maintains a strictly monotonic `observation_ordinal: u64` (initialized to `0`, incremented by `1` for each persisted logical-line version or non-empty spatial transaction, and saved in every `COMMIT`). Every event in a session has a unique, total chronological order:

```text
(timestamp_ns, observation_ordinal)
```

### 3.5 Spatial Timing Constants

```text
SECOND_NS     = 1_000_000_000
BEAT_NS       =    62_500_000
BEATS_PER_GOP = 16
```

Each `SPATIAL` span defines its own timeline origin at `span.start_ns`. An event at session timestamp $T \ge \text{span.start\_ns}$ maps to:

```text
relative_ns = T - span.start_ns
gop_index   = relative_ns / SECOND_NS
beat_index  = (relative_ns % SECOND_NS) / BEAT_NS
```

Integer division truncates toward zero. Events landing exactly on a beat or GOP boundary belong to the interval starting at that boundary.

---

## 4. Spatial Recording Model

### 4.1 Boundary States and Half-Open Beats

Let $S_{g,b}$ denote the canonical terminal state immediately prior to events in beat $b \in [0, 15]$ of GOP $g$. Keyframe anchor $I_g$ is defined as:

$$I_g = S_{g,0}$$

Beat $b$ contains all non-empty transactions in the half-open interval:

$$[\text{span.start\_ns} + g \cdot \text{SECOND\_NS} + b \cdot \text{BEAT\_NS},\; \text{span.start\_ns} + g \cdot \text{SECOND\_NS} + (b + 1) \cdot \text{BEAT\_NS})$$

Applying beat $b$ transitions $S_{g,b} \rightarrow S_{g,b+1}$. For any complete 1-second GOP:

$$S_{g,16} = I_{g+1} = S_{g+1,0}$$

Adjacent GOPs share their boundary `STATE_ANCHOR` component on disk (`gop[g].right_anchor_offset == gop[g+1].left_anchor_offset`).

### 4.2 Dual Per-Beat Representations

Each occupied beat in a sealed GOP stores up to two components:

1. **`BEAT_PATCH` (Aggregate Boundary Patch):** Net sorted key-value difference between $S_{g,b}$ and $S_{g,b+1}$. Enables coarse seeking to any beat boundary in $\le 8$ patch applications without decoding or replaying sub-beat journals. If a cell mutates $A \rightarrow B \rightarrow A$ within beat $b$, it is absent from `BEAT_PATCH`.
2. **`BEAT_JOURNAL` (Ordered Transaction Log):** Exact sequence of atomic transactions within beat $b$, preserving transient sub-beat animations ($A \rightarrow B \rightarrow A$), scroll steps, and bell effects for $1\times$ playback, slow-motion, single-stepping, and reverse playback.

---

## 5. Canonical Terminal State Schema

### 5.1 Primitive Binary Encoding Rules

Unless explicitly noted otherwise:

- All integers (`u8`, `u16`, `u32`, `u64`, `i32`) are little-endian; signed integers use two’s complement.
- Structs and arrays are serialized field-by-field with **zero padding bytes**.
- UTF-8 strings carry no NUL terminator.
- `blob`: `length:u32` followed by `length` raw bytes.
- `optional_blob`: `present:u8` (`0` or `1`), followed by a `blob` iff `present == 1`.
- File offsets are `u64`; `0` means absent.
- `slab_ref`: a `u64` encoding `((component_file_offset << 16) | intra_page_offset)`, where `component_file_offset` ($32 \le \text{offset} < 2^{48}$) points to a single-page `SIDECAR_SLAB` `COMPONENT` record and `intra_page_offset` ($0 \le \text{offset} < 65{,}536$) is the byte offset inside that slab’s uncompressed payload. `0` means absent.

### 5.2 State Map (`STATE_ANCHOR` Payload)

A canonical state image is a sorted map starting at byte `0` of a `STATE_ANCHOR` component:

```text
entry_count:u32
entries[entry_count]:
    key:Key             // 10 bytes
    value:blob          // 4-byte length + payload bytes
```

`Key` is exactly **10 bytes**:

```text
kind:u8
buffer:u8               // 0 = primary, 1 = alternate (0 for global keys)
index:u64
```

Entries MUST be strictly ordered lexicographically by `(kind, buffer, index)`.

### 5.3 State Key Definitions

| `kind` | `buffer` | `index` | Value Layout & Constraints |
|---:|---:|---|---|
| `0` | `0` | `0` | **Dimensions (8 B):** `columns:u32`, `rows:u32` (each `1..=32768`) |
| `0` | `0` | `1` | **Active Buffer (1 B):** `active:u8` (`0` = primary, `1` = alternate) |
| `0` | `0` | `2` | **Mode Flags (8 B):** `flags:u64` bitset (§5.4) |
| `0` | `0` | `3` | **Mouse Mode (1 B):** `mode:u8` (`0`=none, `1`=click, `2`=drag, `3`=move) |
| `0` | `0` | `4` | **Window Title (0..65536 B):** raw UTF-8 title bytes inside `value` blob |
| `0` | `0` | `5` | **Default Colors (9 B):** `fg_rgb[3]`, `bg_rgb[3]`, `cursor_rgb[3]` |
| `1` | `0..=1` | `0` | **Cursor State (12 B):** per-buffer cursor record (§5.5) |
| `2` | `0..=1` | `row` (`0..rows-1`) | **Row Metadata (21 B):** per-row lineage and wrap state (§5.8) |
| `3` | `0..=1` | `((uint64_t)row << 32) \| col` | **Cell ($\ge 33$ B):** 33 B for `text_len <= 4` (§5.7) |
| `4` | `0` | `0..=255` | **Palette Entry (3 B):** `r:u8`, `g:u8`, `b:u8` |
| `5` | `0` | `hyperlink_id` (`>= 1`) | **Hyperlink:** `id_param:blob` ($\le 1024$ B), `uri:blob` ($\le 16384$ B) |

### 5.4 Mode Flags (`u64` Bitset)

| Bit | Terminal Mode |
|---:|---|
| 0 | Application cursor keys (`DECCKM`) |
| 1 | Application keypad (`DECKPAM`) |
| 2 | Bracketed paste (`?2004`) |
| 3 | Focus reporting (`?1004`) |
| 4 | Autowrap (`DECAWM`) |
| 5 | Origin mode (`DECOM`) |
| 6 | Insert mode (`IRM`) |
| 7 | Newline / linefeed mode (`LNM`) |
| 8 | Reverse-video screen (`DECSCNM`) |
| 9 | Synchronized output active (`?2026`) |

Bits `10..63` MUST be `0` in version 1.

### 5.5 Cursor State (12 Bytes)

```text
row:u32
column:u32
shape:u8            // 0 = block, 1 = underline, 2 = bar
blink:u8            // 0 or 1
visible:u8          // 0 or 1
wrap_pending:u8     // 0 or 1
```

### 5.6 Color (5 Bytes) and Style (24 Bytes)

```text
Color (5 bytes):
    kind:u8         // 0 = default (value=0), 1 = indexed (0..255), 2 = RGB (0x00RRGGBB)
    value:u32

Style (24 bytes):
    flags:u32       // bit0=Bold, bit1=Faint(SGR2), bit2=Italic, bit3=Blink,
                    // bit4=Reverse, bit5=Conceal, bit6=Strike, bit7=Overline; bits 8..31 = 0
    underline:u8    // 0=none, 1=single, 2=double, 3=curly, 4=dotted, 5=dashed
    foreground:Color
    background:Color
    underline_color:Color
    hyperlink_id:u32 // 0 = none; >0 references State key kind=5 (SPATIAL) or Catalog kind=3 (LOGICAL)
```

### 5.7 Uniform-Prefix Cell ($\ge 33$ Bytes; 33 Bytes Common Case)

```text
role:u8                     // 0 = empty, 1 = grapheme-leading, 2 = wide continuation
width:u8                    // 1 for empty; 1 or 2 for leading; 0 for continuation
meaningful:u8               // 0 = unused/erased padding, 1 = emitted content
style:Style                 // 24 bytes
text_len:u16                // UTF-8 byte length of grapheme (0..=4096)
inline_text:u8[4]           // first min(text_len, 4) bytes, right-padded with 0x00
overflow_text:u8[text_len > 4 ? text_len - 4 : 0]
```

Invariants:

1. **Uniform 33-byte fast path:** Empty cells (`role=0`), continuation cells (`role=2`), ASCII characters, box-drawing glyphs, 3-byte Braille spinners, 2-column CJK ideographs, and single-codepoint emojis all have `text_len <= 4` and serialize to **33 bytes**, guaranteeing transitions among them use single-delta `KEY_XOR` (`op = 0`) rather than two-blob `KEY_REPLACE`.
2. **Wide-character atomicity:** A width-2 leading cell at `(row, col)` MUST be paired with a `role=2, width=0` continuation cell at `(row, col+1)` within the same transaction. Overwriting either half updates both cells in the same transaction.
3. **Spatial blank normalization:** On rows where `RowMetadata.ending == 3` (`SPATIAL`), any cell representing either an empty cell or a single ASCII space (`0x20`) with `flags == 0`, `underline == 0`, `foreground.kind == 0`, `underline_color.kind == 0`, and `hyperlink_id == 0` MUST be normalized to `role = 0`, `width = 1`, `meaningful = 0`, `text_len = 0`, `inline_text = [0,0,0,0]` (preserving `style.background`).

### 5.8 Row Metadata (21 Bytes)

```text
logical_line_id:u64         // 0 = none; >0 links row to LOGICAL line_id
start_glyph:u64             // starting glyph index in logical_line_id (0 if none)
used_columns:u32            // 0..=columns
ending:u8                   // 0 = open, 1 = hard LF, 2 = soft wrap, 3 = spatial row
```

### 5.9 Anchor Completeness

A `STATE_ANCHOR` MUST contain: global keys `0..5` (`kind=0`), cursor states (`kind=1`) for both buffers `0` and `1`, row metadata (`kind=2`) for `0..rows-1` in both buffers, all `rows * columns` cells (`kind=3`) in both buffers, all 256 palette entries (`kind=4`), and every `hyperlink_id` (`kind=5`) referenced by any cell in either buffer.

---

## 6. Reversible Changes, Scroll Primitives, and Fake-Damage Suppression

### 6.1 Primitive Change Records

Every change begins with `op:u8`:

#### `op = 0`: `KEY_XOR`
Valid when `key` exists in both `before` and `after` states with equal serialized length `length > 0` and `delta` contains at least one nonzero byte:

```text
op:u8 = 0
key:Key                     // 10 bytes
length:u32
delta:u8[length]            // before[i] XOR after[i]
```

Both `apply` and `undo` XOR the existing value in place with `delta`.

#### `op = 1`: `KEY_REPLACE`
Used when `key` is created (`before.present=0`), deleted (`after.present=0`), or changes byte length (`before != after`):

```text
op:u8 = 1
key:Key                     // 10 bytes
before:optional_blob
after:optional_blob
```

`apply` writes `after` (or removes `key` if `after.present == 0`); `undo` restores `before` (or removes `key` if `before.present == 0`).

#### `op = 2`: `ROW_SHIFT` (Valid in `BEAT_JOURNAL` only)
Encodes a vertical scroll inside `[top_row, bottom_row]` of `buffer` in $O(\text{columns})$ space:

```text
op:u8 = 2
buffer:u8                   // 0 or 1
top_row:u32
bottom_row:u32              // top_row <= bottom_row < rows
delta_rows:i32              // nonzero; 1 <= abs(delta_rows) <= (bottom_row - top_row + 1)
evicted_count:u32
evicted_entries[evicted_count]:
    key:Key
    value:blob
inserted_count:u32
inserted_entries[inserted_count]:
    key:Key
    value:blob
```

Let $k = |\text{delta\_rows}|$. Key row extraction and re-indexing rules:
- For `key.kind == 2`: `row = key.index`; shifted key has `index = new_row`.
- For `key.kind == 3`: `row = (uint32_t)(key.index >> 32)`, `col = (uint32_t)key.index`; shifted key has `index = ((uint64_t)new_row << 32) | col`.

Semantics:
- **Scroll Up (`delta_rows == -k`):**
  - *Forward (`apply`):* Verify and remove all `kind in {2, 3}` keys in `buffer` with `row in [top_row, top_row + k - 1]` (matching `evicted_entries`); re-index all `kind in {2, 3}` keys in `buffer` with `row in [top_row + k, bottom_row]` to `new_row = row - k`; insert `inserted_entries` (all having `row in [bottom_row - k + 1, bottom_row]`).
  - *Reverse (`undo`):* Remove all `kind in {2, 3}` keys in `buffer` with `row in [bottom_row - k + 1, bottom_row]`; re-index `row in [top_row, bottom_row - k]` to `new_row = row + k`; insert `evicted_entries`.
- **Scroll Down (`delta_rows == +k`):**
  - *Forward (`apply`):* Remove `row in [bottom_row - k + 1, bottom_row]` (`evicted_entries`); re-index `row in [top_row, bottom_row - k]` to `new_row = row + k`; insert `inserted_entries` (in `[top_row, top_row + k - 1]`).
  - *Reverse (`undo`):* Remove `row in [top_row, top_row + k - 1]`; re-index `row in [top_row + k, bottom_row]` to `new_row = row - k`; insert `evicted_entries`.

`evicted_entries` and `inserted_entries` MUST each be strictly sorted by `Key` and supply complete row metadata + `columns` cells for each inserted/evicted row.

### 6.2 `BEAT_JOURNAL` and Atomic Transactions

A `BEAT_JOURNAL` (`component_kind = 3`) payload starts at byte `0` with:

```text
event_count:u32             // > 0; MUST equal GOP.beats[b].event_count
transactions[event_count]:
    observation_ordinal:u64
    event_kind:u8           // 0=update, 1=resize, 2=buffer_switch, 3=viewport_reconstruct
    change_count:u32
    changes[change_count]   // op in {0, 1, 2}
    effect_count:u16
    effects[effect_count]:u8 // 0 = bell, 1 = sync_hold, 2 = sync_release
```

To undo a transaction, apply the inverse of `changes[i]` in reverse order (`i = change_count - 1` down to `0`).

### 6.3 Fake-Damage and Idempotent Redraw Suppression

To prevent storage bloat and blank-screen playback flicker when TUI frameworks clear and redraw identical content:

1. **Host-Flush & Synchronized Output Coalescing:**
   - When `DECSET 2026` is inactive, the host processes an entire single `read()` chunk from the PTY/pipe through its emulator and emits **one** net transaction representing the difference from pre-chunk state to post-chunk state (preserving any net `ROW_SHIFT` scrolls).
   - When `CSI ? 2026 h` (Synchronized Output) is active, the host holds mutations across reads until `CSI ? 2026 l`. If a synchronized batch crosses a `62.5 ms` beat boundary (or hits a `100 ms` timeout), the host flushes the net changes accumulated in the ending beat with `effect = 1 (sync_hold)`, and emits `effect = 2 (sync_release)` on the transaction that closes the synchronized batch.
2. **Mandatory Library No-Op Filtering (`th_record_transaction`):**
   - Apply spatial blank normalization (§5.7) to all touched spatial cells.
   - Strip every `KEY_XOR` whose `delta` bytes are all `0x00` and every `KEY_REPLACE` where `before` and `after` are identical.
   - Collapse consecutive `KEY_XOR`/`KEY_REPLACE` edits to the same `Key` within a transaction (when not separated by a `ROW_SHIFT` affecting that key) into a single net change; if the net change equals the pre-transaction value, omit the key completely.
   - **Silent Drop Rule:** If `change_count == 0` and `effect_count == 0` after filtering, `th_record_transaction` MUST return `TH_OK` without allocating an `observation_ordinal`, appending to the journal, or incrementing `event_count`.

### 6.4 `BEAT_PATCH` Payload

A `BEAT_PATCH` (`component_kind = 2`) payload starts at byte `0` with:

```text
change_count:u32            // > 0
changes[change_count]       // op in {0, 1} ONLY, strictly sorted by Key
```

Every key whose value at $S_{g,b+1}$ equals its value at $S_{g,b}$ MUST be omitted. If no keys differ across the beat, no `BEAT_PATCH` component is written (`GOP.beats[b].patch_offset = 0`).

---

## 7. Logical Text, Themes, Hyperlinks, and Sidecar Slabs

### 7.1 Concurrent Logical Lines and Revisions

Each logical line has a `line_id: u64` (`>= 1`, sequential). Multiple lines MAY remain open (`ending == 0`) concurrently (e.g., interleaved `stdout` and `stderr` partial lines). Each edit or line-ending transition writes a new immutable `LINE_VERSION` (`version = 0, 1, 2, ...`).

### 7.2 `TEXT_BYTES` (`component_kind = 4`) and `THEME` (`component_kind = 5`)

- **`TEXT_BYTES`:** Raw UTF-8 glyph bytes without escape sequences, split across $\le 64\text{ KiB}$ pages.
- **`THEME`:** Fixed **777-byte** payload:
  ```text
  default_fg_rgb:u8[3]
  default_bg_rgb:u8[3]
  default_cursor_rgb:u8[3]
  palette_rgb:u8[768]       // 256 * 3 RGB bytes
  ```
  `th_writer` hashes and deduplicates 777-byte themes across the session, assigning `theme_id: u32` (`>= 1`) registered in `Catalog` (`object_kind = 4`).

### 7.3 `SIDECAR_SLAB` (`component_kind = 6`)

To avoid per-line container framing overhead and allow Zstandard to compress hundreds of adjacent metadata records together, sidecar objects are packed back-to-back into single-page `SIDECAR_SLAB` components (`1..=65,536` uncompressed bytes, **no slab header** at byte `0`). Each record begins with `entry_tag: u8` at its `intra_page_offset`:

#### `entry_tag = 1`: `LINE_VERSION` (75 Bytes)
```text
entry_tag:u8 = 1
line_id:u64
version:u64
run_id:u64
span_id:u64
first_ns:u64
observed_ns:u64
observation_ordinal:u64
source:u8                   // 0 = merged/unknown, 1 = stdout, 2 = stderr, 3 = PTY
ending:u8                   // 0 = open, 1 = hard LF, 2 = run ended w/o LF, 3 = layout break
cursor_glyph:u64            // UINT64_MAX = no cursor association
text_root:u64               // slab_ref to TEXT_LEAF or TEXT_NODE; 0 = empty line
```

#### `entry_tag = 2`: `TEXT_LEAF` ($27 + 27 \times \text{glyph\_count}$ Bytes; max 6,939 Bytes)
```text
entry_tag:u8 = 2
text_component_offset:u64   // file offset of TEXT_BYTES COMPONENT record
byte_offset:u64             // UTF-8 start offset within TEXT_BYTES component
byte_length:u32             // total UTF-8 bytes across all glyphs in leaf
theme_id:u32                // Catalog (4, theme_id)
glyph_count:u16             // 1..=256
glyphs[glyph_count]:
    byte_length:u16         // > 0; sum(glyphs[i].byte_length) == byte_length
    display_width:u8        // 0, 1, or 2
    style:Style             // 24 bytes
```

#### `entry_tag = 3`: `TEXT_NODE` ($4 + 24 \times \text{child\_count}$ Bytes; max 3,076 Bytes)
Immutable balanced piece-tree internal node for long or heavily edited lines:
```text
entry_tag:u8 = 3
height:u8                   // 1..=16 (height 1 children are TEXT_LEAF; >1 are height-1 TEXT_NODE)
child_count:u16             // 1..=128
children[child_count]:
    child_ref:u64           // slab_ref
    subtree_bytes:u64
    subtree_glyphs:u64
```

#### `entry_tag = 4`: `HYPERLINK` ($13 + \text{id\_len} + \text{uri\_len}$ Bytes; max 17,421 Bytes)
Deduplicated OSC 8 target registered in `Catalog` (`object_kind = 3`, `object_id = hyperlink_id`):
```text
entry_tag:u8 = 4
hyperlink_id:u32            // >= 1
id_param:blob               // length <= 1024 bytes
uri:blob                    // length <= 16384 bytes
```

---

## 8. Unwrapping, Reflow, and Historical Backfill

1. **Deterministic Unwrapping:** Rows linked by terminal soft wraps (`RowMetadata.ending == 2`) join into a single logical line without inserting whitespace or `LF`. Hard newlines (`ending == 1`) are preserved.
2. **Width Reflow:** Given target width $W \ge 1$, glyphs wrap greedily by `display_width` without splitting graphemes. A glyph with `display_width > W` occupies one clipped visual row by itself while preserving its underlying UTF-8 bytes.
3. **Viewport Growth Backfill & Span Continuity:** Growing a shell/console viewport queries preceding logical lines, reflows them to $W$, and backfills upper rows. When transitioning from a `LOGICAL` span to a `SPATIAL` span (`th_begin_spatial_span`), screen rows originating from logical scrollback retain their `(logical_line_id, start_glyph)` in `RowMetadata` so subsequent resizes never duplicate lines.

---

## 9. Recording Pipeline, Spooling, and Shortened Final GOPs

### 9.1 GOP Sealing Pipeline

When recording time reaches or passes `(gop_index + 1) * SECOND_NS`:

1. Materialize and write `right_anchor` as an independent `STATE_ANCHOR` component.
2. Build sorted `BEAT_PATCH` payloads for all beats in `0..15` with net changes.
3. Construct prefix $P = L' \,\|\, R'$ from `left_anchor` and `right_anchor` (§11.2), and compress all non-empty `BEAT_PATCH` and `BEAT_JOURNAL` components.
4. Write the `GOP` record; retain `right_anchor` in RAM as the next GOP’s `left_anchor`.

### 9.2 Memory Budget and Temporary Spool

If unsealed journal bytes within an active 1-second GOP exceed `cfg.max_gop_ram_bytes`, immutable raw journal chunks spill to `th_spool_io` and are read back sequentially when `right_anchor` seals the GOP. If no spool is configured or `th_spool_io.write_at` fails, `th_writer` returns `TH_ERR_SPOOL_FULL` (or `TH_ERR_BUDGET_EXCEEDED`) with atomic rollback of the rejected call.

### 9.3 Exact Shortened Final GOP Arithmetic

When `th_end_span` closes a `SPATIAL` span at `span.end_ns`, let $D_{\text{span}} = \text{span.end\_ns} - \text{span.start\_ns}$:

- **Zero-duration span ($D_{\text{span}} == 0$):** Write updated `SPAN` record to `Catalog`; emit **zero** `GOP` records. Seeking to `span.start_ns` loads `SPAN.initial_state_offset`.
- **Positive-duration span ($D_{\text{span}} > 0$):** Total GOPs in the span is:

$$\text{gop\_count} = \left\lfloor \frac{D_{\text{span}} + \text{SECOND\_NS} - 1}{\text{SECOND\_NS}} \right\rfloor$$

The final GOP (`gop_index = gop_count - 1`) has duration:

$$D_{\text{gop}} = D_{\text{span}} - (\text{gop\_count} - 1) \cdot \text{SECOND\_NS} \in [1,\; \text{SECOND\_NS}]$$

Capture `right_anchor` at `span.end_ns`. Active beat count in this final GOP is:

$$\text{beat\_count} = \left\lfloor \frac{D_{\text{gop}} + \text{BEAT\_NS} - 1}{\text{BEAT\_NS}} \right\rfloor \in [1, 16]$$

Beats $0 \dots \text{beat\_count} - 2$ have duration $\text{BEAT\_NS}$. Beat $\text{beat\_count} - 1$ has duration:

$$D_{\text{last}} = D_{\text{gop}} - (\text{beat\_count} - 1) \cdot \text{BEAT\_NS} \in [1,\; \text{BEAT\_NS}]$$

Slots $\text{beat\_count} \dots 15$ in the `GOP` record MUST have `patch_offset = 0`, `journal_offset = 0`, and `event_count = 0`.

---

## 10. Seeking, Reverse Traversal, and Playback Scheduling

### 10.1 Bidirectional Boundary Seek

Given a GOP with duration $D_{\text{gop}} = \text{gop.end\_ns} - \text{gop.start\_ns}$ and active `beat_count` $\in [1, 16]$ (§9.3), reconstructing boundary $b \in [0, \text{beat\_count}]$ ($S_{g,b}$):

```text
if b <= (beat_count / 2):
    state = decode_anchor(gop.left_anchor_offset)
    for i = 0 through b - 1:
        if gop.beats[i].patch_offset != 0:
            apply_patch_forward(state, gop.beats[i].patch_offset)
else:
    state = decode_anchor(gop.right_anchor_offset)
    for i = beat_count - 1 down through b:
        if gop.beats[i].patch_offset != 0:
            apply_patch_reverse(state, gop.beats[i].patch_offset)
```

Maximum patches applied is $\lfloor 16 / 2 \rfloor = 8$.

### 10.2 Sub-Beat Timing and Symmetric Sync Hold

For beat $b$ of duration $D$ (`BEAT_NS` or $D_{\text{last}}$) with $N = \text{event\_count} > 0$, transaction $i \in [0, N - 1]$ is scheduled at:

$$t_i = t_{\text{beat}} + \left\lfloor \frac{(2i + 1) \cdot D}{2N} \right\rfloor$$

- **Synchronized presentation gating:** During forward playback at $\le 2\times$, encountering `effect = 1 (sync_hold)` defers visual presentation (while continuing to apply mutations in order) until `effect = 2 (sync_release)` or $100\text{ ms}$ of source time elapses. During **reverse playback**, encountering `effect = 2 (sync_release)` begins the hold and `effect = 1 (sync_hold)` releases it.
- **Power-of-two batching:**
  - $\le 1\times$: Present individual transactions at $t_i$.
  - $2\times$: Present two batches per beat: indices $[0, \lceil N/2 \rceil)$ at $t_{\text{beat}} + D/4$, and $[\lceil N/2 \rceil, N)$ at $t_{\text{beat}} + 3D/4$.
  - $4\times$: One complete beat per presentation step (`15.625 ms` wall interval = `64 Hz`).
  - $8\times$ / $16\times$: Two / four beats per presentation step.

---

## 11. Compression Architecture (Zstandard + Bidirectional Prefix)

### 11.1 Page Framing

Every component’s uncompressed payload is split into consecutive pages of `1..=65,536` uncompressed bytes (`SIDECAR_SLAB` and `THEME` components MUST have `page_count == 1`). Each page is encoded independently:

- `codec = 0` (`STORED`): uncompressed bytes verbatim.
- `codec = 1` (`ZSTD`): single RFC 8878 Zstandard frame decoding to `uncompressed_length` bytes. If compressed frame length $\ge$ `uncompressed_length`, the encoder MUST write `codec = 0` (`STORED`).

### 11.2 Bidirectional Anchor Prefix Conditioning

| `component_kind` | Name | `left_anchor`, `right_anchor` | Zstandard Raw Content Prefix |
|---:|---|---|---|
| `1` | `STATE_ANCHOR` | `0, 0` | None |
| `2` | `BEAT_PATCH` | `nonzero, nonzero` | $P = L' \,\|\, R'$ |
| `3` | `BEAT_JOURNAL` | `nonzero, nonzero` | $P = L' \,\|\, R'$ |
| `4` | `TEXT_BYTES` | `0, 0` | None |
| `5` | `THEME` | `0, 0` | None |
| `6` | `SIDECAR_SLAB` | `0, 0` | None |

Exact prefix construction for `BEAT_PATCH` and `BEAT_JOURNAL`:

1. Decode `left_anchor` into contiguous uncompressed byte slice $L$, and `right_anchor` into $R$. (Note: `left_anchor_offset` and `right_anchor_offset` MAY be equal if a static GOP shares identical anchor bytes, though ordinarily each GOP boundary writes or reuses distinct anchors; in all cases $P$ concatenates the two slices in order.)
2. Clamp each slice to `2,097,152` bytes (`2 MiB`): $L' = L[0 \dots \min(|L|, 2{,}097{,}152))$, $R' = R[0 \dots \min(|R|, 2{,}097{,}152))$.
3. Concatenate $P = L' \,\|\, R'$ ($\le 4\text{ MiB}$).
4. For every `ZSTD` page of the component, bind $P$ as a **raw content prefix** (`ZSTD_CCtx_refPrefix_advanced(cctx, P, |P|, ZSTD_dct_rawContent)` before compressing the page; `ZSTD_DCtx_refPrefix_advanced(dctx, P, |P|, ZSTD_dct_rawContent)` before decompressing the page).
5. **Window size invariant:** So Zstandard can match across the full prefix $P$ rather than clamping its window to the `64 KiB` page size, encoders SHOULD configure `windowLog` to cover $|P| + \text{uncompressed\_length}$ up to **maximum `windowLog = 23` (`8 MiB`)**, and decoders MUST configure `ZSTD_d_windowLogMax = 23` (`8 MiB`), rejecting any frame requesting $> 8\text{ MiB}$. Encoders SHOULD set `ZSTD_c_contentSizeFlag = 1` and `ZSTD_c_checksumFlag = 0` (outer `PAGE` CRC-32C already verifies both compressed and uncompressed bytes).

---

## 12. Container Format (`THST0001`)

### 12.1 File Header (32 Bytes at Offset `0`)

| Offset | Field | Type / Value | Size |
|---:|---|---|---:|
| 0 | Magic | ASCII `"THST0001"` | 8 |
| 8 | Version | `u16 = 1` | 2 |
| 10 | Header bytes | `u16 = 32` | 2 |
| 12 | Flags | `u32 = 0` | 4 |
| 16 | `session_id` | `u8[16]` | 16 |

### 12.2 Ordinary Record Header (`THR1`, 32 Bytes)

| Offset | Field | Type | Size |
|---:|---|---|---:|
| 0 | Magic | ASCII `"THR1"` | 4 |
| 4 | `record_kind` | `u16` (`1..=7`) | 2 |
| 6 | `flags` | `u16 = 0` | 2 |
| 8 | `record_sequence` | `u64` (starts at `1`, $+1$ per record) | 8 |
| 16 | `payload_length` | `u64` | 8 |
| 24 | `payload_crc32c` | `u32` (CRC-32C over payload bytes) | 4 |
| 28 | `header_crc32c` | `u32` (CRC-32C over header bytes `0..27`) | 4 |

CRC-32C uses Castagnoli reflected polynomial `0x82f63b78`, init `0xffffffff`, final XOR `0xffffffff` (`CRC32C("123456789") == 0xe3069283`).

### 12.3 Record Payloads by `record_kind`

- **`1 = PAGE` ($16 + \text{data\_len}$ B):**
  `page_index:u32`, `codec:u16` (`0`=`STORED`, `1`=`ZSTD`), `reserved:u16=0`, `uncompressed_length:u32` (`1..=65536`), `uncompressed_crc32c:u32`, `data:u8[payload_length - 16]`.
- **`2 = COMPONENT` ($32 + 8 \times \text{page\_count}$ B):**
  `component_kind:u16` (`1..=6`), `flags:u16=0`, `uncompressed_length:u64`, `left_anchor_offset:u64`, `right_anchor_offset:u64`, `page_count:u32`, `page_offsets:u64[page_count]`.
- **`3 = RUN` ($34 + \text{model\_len}$ B):**
  `run_id:u64`, `start_ns:u64`, `end_ns:u64`, `transport:u8`, `exit_kind:u8`, `exit_value:i32`, `terminal_model:blob`.
- **`4 = SPAN` (41 B):**
  `span_id:u64`, `run_id:u64`, `start_ns:u64`, `end_ns:u64`, `representation:u8`, `initial_state_offset:u64`.
- **`5 = GOP` (432 B):**
  `span_id:u64`, `gop_index:u64`, `start_ns:u64`, `end_ns:u64`, `left_anchor_offset:u64`, `right_anchor_offset:u64`, followed by `beats[16]` of `(patch_offset:u64, journal_offset:u64, event_count:u64)`.
- **`6 = INDEX_NODE` ($8 + 32 \times \text{count}$ B):** See §13.1.
- **`7 = COMMIT` (56 B payload; 88 B total record):** See §14.1.

### 12.4 Strict Backward-Reference Ordering

Every nonzero offset inside a record MUST point to an earlier offset in the file (`32 <= target_offset < this_record_offset`). Specifically, when opening a `SPATIAL` span:
1. Write initial `STATE_ANCHOR` pages and `COMPONENT`.
2. Write initial `SPAN` record (`end_ns = UINT64_MAX`, `record_sequence = s_init`).
3. Later, write `GOP 0` (`start_ns = span.start_ns`, `record_sequence = s_gop0 > s_init`).
4. When closing the span, write an updated `SPAN` record with final `end_ns` and update **only** `Catalog` (`tree_kind = 1`), leaving `Spatial timeline` pointing to `(span.start_ns, s_init)` before `(span.start_ns, s_gop0)`.

---

## 13. Persistent Copy-on-Write B-Tree Indexes

### 13.1 `INDEX_NODE` Payload

```text
tree_kind:u8                // 1..=4
level:u8                    // 0 = leaf; 1..=16 = internal
count:u16                   // 1..=128
reserved:u32 = 0
entries[count]:
    key0:u64
    key1:u64
    target_offset:u64
    auxiliary:u64
```

Keys `(key0, key1)` are strictly increasing. Internal nodes (`level > 0`) store each child node’s inclusive maximum `(key0, key1)` with `target_offset` pointing to the child `INDEX_NODE` and `auxiliary = 0`.

### 13.2 Tree Schemas

| `tree_kind` | Name | `(key0, key1)` | Leaf `target_offset` | Leaf `auxiliary` |
|---:|---|---|---|---|
| `1` | `Catalog` | `(object_kind, object_id)` | File offset (`RUN`/`SPAN`/`THEME`) or `slab_ref` (`HYPERLINK`) | `0` |
| `2` | `Spatial timeline` | `(start_ns, record_sequence)` | Initial `SPAN` or `GOP` file offset | `span_id` |
| `3` | `Logical lines` | `(line_id, version)` | `slab_ref` to `LINE_VERSION` | `observed_ns` |
| `4` | `Text timeline` | `(observed_ns, observation_ordinal)` | `slab_ref` to `LINE_VERSION` | `line_id` |

`Catalog` `object_kind` codes: `1 = RUN`, `2 = SPAN`, `3 = HYPERLINK`, `4 = THEME`.

### 13.3 Index Lookup Rules

- **Floor lookup:** When searching for key $\le K$, if the first leaf slot found is $> K$, step backward one slot (crossing to the preceding leaf node if at slot `0`).
- **Historical line version at time $T$:** Floor-lookup `(line_id, UINT64_MAX)` in `Logical lines`; if `auxiliary` (`observed_ns`) $> T$, binary-search/walk backward within `key0 == line_id` using `auxiliary <= T` before decoding any `SIDECAR_SLAB`.
- **Spatial seek to time $T$:** Floor-lookup `(T, UINT64_MAX)` in `Spatial timeline`. Resolve `(2, auxiliary)` (`span_id`) in `Catalog` to obtain authoritative `SPAN.end_ns` and `SPAN.representation`. If `SPAN.representation == SPATIAL` and $T \le \text{SPAN.end\_ns}$:
  - If $T == \text{SPAN.start\_ns}$, load `SPAN.initial_state_offset` directly.
  - If the floor lookup landed on a `GOP` record, apply §10.1 on that `GOP` (clamping to `right_anchor` if $T == \text{SPAN.end\_ns}$).

---

## 14. Commit Protocol and Crash Recovery

### 14.1 `COMMIT` Record (`record_kind = 7`, 56-Byte Payload, 88 Bytes Total)

```text
previous_commit_offset:u64
catalog_root:u64
spatial_timeline_root:u64
logical_line_root:u64
text_timeline_root:u64
committed_through_ns:u64
last_observation_ordinal:u64
```

### 14.2 Trailing Commit Locator (32 Bytes)

Written immediately after every `COMMIT` record:

```text
magic:u8[8]                 // ASCII "THEND001"
commit_offset:u64
committed_end:u64           // locator_offset + 32
crc32c:u32                  // CRC-32C of all 32 bytes with crc32c field zeroed
reserved:u32 = 0
```

### 14.3 Recovery Procedure

On open, check the final 32 bytes; if invalid, scan backward in `64 KiB` windows for `"THEND001"`. Accept the highest-offset candidate at `locator_offset` where:
1. `locator.crc32c` validates and `locator.reserved == 0`,
2. `locator_offset + 32 == locator.committed_end`,
3. `locator.commit_offset + 88 == locator_offset` and `locator.commit_offset >= 32`, and
4. the `THR1` record at `commit_offset` is a valid `COMMIT` (`record_kind == 7`, `payload_length == 56`, valid header and payload CRCs, all nonzero roots $< \text{commit\_offset}$).

If no valid locator exists in a newly created 32-byte header-only file, expose an empty session (`last_observation_ordinal = 0`). Any bytes beyond `committed_end` are uncommitted tail garbage and ignored by readers (and truncated/overwritten when reopening a writer).

---

## 15. Exports

1. **Plain Text (`th_export_text`):** Emits UTF-8 glyphs of each logical line (`latest` version, or version active at timestamp `at_ns`), emitting `\n` (`0x0A`) iff `ending == 1`. Soft wraps (`ending == 2`) and open/unterminated lines (`ending in {0, 2, 3}`) never emit fabricated newlines.
2. **Formatted ANSI (`th_export_ansi`):** Same logical line selection, emitting minimal SGR diffs (`ESC [ ... m`, including `2` for faint, `4:x` or fallback `4` for underline styles, `38;2`/`48;2`/`58;2` RGB or `38;5`/`48;5` indexed colors) and OSC 8 transitions (`ESC ] 8 ; id=... ; uri ESC \`), ending with `ESC [ 0 m` and OSC 8 close if active.
3. **Timestamped Export:** Optional prefix callback or ISO-8601 / nanosecond delta prefix using `first_ns` (or `observed_ns` in revision mode).
4. **Spatial Snapshot (`th_export_snapshot`):** Reconstructs state at target time/event and renders both or active buffer rows as plain UTF-8 lines or full ANSI screen output.

---

## 16. Security and Untrusted-Archive Validation Rules

Readers MUST treat all archive bytes as untrusted and reject (`TH_ERR_CORRUPT`) on any violation:

1. **DAG acyclicity:** Every child/component/page/anchor offset MUST satisfy `32 <= target < parent_record_offset`; every `slab_ref` MUST satisfy `32 <= (ref >> 16) < parent_record_offset`.
2. **Bounded trees:** `INDEX_NODE.level <= 16`, `1 <= count <= 128`, child level `== parent.level - 1`, keys strictly increasing.
3. **Bounded geometry & blobs:** `columns` and `rows` in `1..=32768` and `columns * rows <= 16,777,216` (`16M` cells max per buffer) to prevent allocation bombs; `Cell.text_len <= 4096`; `HYPERLINK` `id_param <= 1024`, `uri <= 16384`.
4. **Strict map sorting:** `STATE_ANCHOR`, `BEAT_PATCH`, and `ROW_SHIFT` entry lists MUST have strictly increasing `Key`s.
5. **Bounded decompression:** `PAGE.uncompressed_length` in `1..=65536`; Zstandard `windowLog <= 23` (`8 MiB`); decoded byte count MUST equal `uncompressed_length` exactly (trailing unread frame bytes or truncated frames are errors); `uncompressed_crc32c` MUST match.
6. **Piece-tree bounds:** `TEXT_NODE.height <= 16`; `subtree_glyphs` and `subtree_bytes` MUST equal the exact sum of children (no integer overflow).

---

## 17. Complete Public C11 API Contract (`th.h`)

<details open>
<summary><strong><code>include/th.h</code> — Normative C11 Header (Click to collapse)</strong></summary>

```c
#ifndef TH_H
#define TH_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define TH_VERSION_MAJOR 1
#define TH_SECOND_NS     1000000000ULL
#define TH_BEAT_NS       62500000ULL
#define TH_BEATS_PER_GOP 16U
#define TH_NO_TIME       UINT64_MAX
#define TH_NO_CURSOR     UINT64_MAX

typedef enum {
    TH_OK                  =  0,
    TH_ERR_INVALID_ARG     = -1,
    TH_ERR_IO              = -2,
    TH_ERR_CORRUPT         = -3,
    TH_ERR_UNSUPPORTED     = -4,
    TH_ERR_BUDGET_EXCEEDED = -5,
    TH_ERR_SPOOL_FULL      = -6,
    TH_ERR_NOT_FOUND       = -7,
    TH_ERR_EOF             = -8
} th_status;

typedef enum { TH_TRANSPORT_PIPE = 0, TH_TRANSPORT_PTY = 1 } th_transport;
typedef enum { TH_REPR_LOGICAL = 0, TH_REPR_SPATIAL = 1 } th_repr;
typedef enum {
    TH_EXIT_RUNNING   = 0,
    TH_EXIT_EXITED    = 1,
    TH_EXIT_SIGNALLED = 2,
    TH_EXIT_UNKNOWN   = 3
} th_exit_kind;

typedef enum {
    TH_SOURCE_MERGED = 0,
    TH_SOURCE_STDOUT = 1,
    TH_SOURCE_STDERR = 2,
    TH_SOURCE_PTY    = 3
} th_line_source;

typedef enum {
    TH_ENDING_OPEN         = 0,
    TH_ENDING_HARD_LF      = 1,
    TH_ENDING_RUN_EOF      = 2,
    TH_ENDING_LAYOUT_BREAK = 3
} th_line_ending;

typedef enum {
    TH_ROW_OPEN      = 0,
    TH_ROW_HARD_LF   = 1,
    TH_ROW_SOFT_WRAP = 2,
    TH_ROW_SPATIAL   = 3
} th_row_ending;

typedef enum {
    TH_COLOR_DEFAULT = 0,
    TH_COLOR_INDEXED = 1,
    TH_COLOR_RGB     = 2
} th_color_kind;

typedef enum {
    TH_EVENT_UPDATE               = 0,
    TH_EVENT_RESIZE               = 1,
    TH_EVENT_BUFFER_SWITCH        = 2,
    TH_EVENT_VIEWPORT_RECONSTRUCT = 3
} th_event_kind;

typedef enum {
    TH_EFFECT_BELL         = 0,
    TH_EFFECT_SYNC_HOLD    = 1,
    TH_EFFECT_SYNC_RELEASE = 2
} th_effect_kind;

typedef enum {
    TH_OP_KEY_XOR     = 0,
    TH_OP_KEY_REPLACE = 1,
    TH_OP_ROW_SHIFT   = 2
} th_change_op;

/* --- I/O & Temporary Spool Interfaces --- */

typedef struct {
    void *ctx;
    int (*append)(void *ctx, const void *data, size_t len, uint64_t *offset_out);
    int (*read_at)(void *ctx, uint64_t offset, void *data, size_t len);
    int (*truncate)(void *ctx, uint64_t new_size); /* optional; used on crash reopen */
    int (*size)(void *ctx, uint64_t *size_out);
    int (*flush)(void *ctx);
    int (*sync)(void *ctx);
} th_io;

typedef struct {
    void *ctx;
    int (*write_at)(void *ctx, uint64_t offset, const void *data, size_t len);
    int (*read_at)(void *ctx, uint64_t offset, void *data, size_t len);
    int (*reset)(void *ctx);
} th_spool_io;

/* --- Canonical Styling, Theme, and State Structures --- */

typedef struct {
    uint8_t  kind;  /* th_color_kind */
    uint32_t value; /* 0, 0..255, or 0x00RRGGBB */
} th_color;

typedef struct {
    uint32_t flags;        /* Bold=1, Faint=2, Italic=4, Blink=8, Rev=16, Conceal=32, Strike=64, Over=128 */
    uint8_t  underline;    /* 0..5 */
    th_color fg;
    th_color bg;
    th_color underline_color;
    uint32_t hyperlink_id; /* 0 = none */
} th_style;

typedef struct {
    uint8_t fg_rgb[3];
    uint8_t bg_rgb[3];
    uint8_t cursor_rgb[3];
    uint8_t palette_rgb[768];
} th_theme;

typedef struct {
    const char *id_param;
    size_t      id_param_len;
    const char *uri;
    size_t      uri_len;
} th_hyperlink;

typedef struct {
    uint8_t     role;       /* 0=empty, 1=leading, 2=continuation */
    uint8_t     width;      /* 0, 1, or 2 */
    uint8_t     meaningful; /* 0 or 1 */
    th_style    style;
    const char *utf8;
    uint16_t    utf8_len;
} th_cell;

typedef struct {
    uint64_t logical_line_id;
    uint64_t start_glyph;
    uint32_t used_columns;
    uint8_t  ending; /* th_row_ending */
} th_row_meta;

typedef struct {
    uint32_t row;
    uint32_t column;
    uint8_t  shape;        /* 0=block, 1=underline, 2=bar */
    uint8_t  blink;        /* 0 or 1 */
    uint8_t  visible;      /* 0 or 1 */
    uint8_t  wrap_pending; /* 0 or 1 */
} th_cursor;

typedef struct {
    uint8_t  kind;
    uint8_t  buffer;
    uint64_t index;
} th_key;

typedef struct {
    uint8_t        op; /* th_change_op */
    th_key         key;
    /* For KEY_XOR / KEY_REPLACE: */
    bool           before_present;
    const uint8_t *before_bytes;
    uint32_t       before_len;
    bool           after_present;
    const uint8_t *after_bytes;
    uint32_t       after_len;
    /* For ROW_SHIFT (op == TH_OP_ROW_SHIFT): */
    uint8_t        shift_buffer;
    uint32_t       top_row;
    uint32_t       bottom_row;
    int32_t        delta_rows;
    const th_key  *evicted_keys;
    const uint8_t *const *evicted_vals;
    const uint32_t *evicted_lens;
    uint32_t       evicted_count;
    const th_key  *inserted_keys;
    const uint8_t *const *inserted_vals;
    const uint32_t *inserted_lens;
    uint32_t       inserted_count;
} th_change;

typedef struct {
    uint8_t          event_kind; /* th_event_kind */
    const th_change *changes;
    uint32_t         change_count;
    const uint8_t   *effects;    /* th_effect_kind values */
    uint16_t         effect_count;
} th_transaction;

/* --- Logical Text Edit Structures --- */

typedef struct {
    const char *utf8;
    uint16_t    utf8_len;
    uint8_t     display_width;
    th_style    style;
} th_glyph;

typedef struct {
    uint64_t        start_glyph;
    uint64_t        removed_glyphs;
    const th_glyph *inserted_glyphs;
    size_t          inserted_count;
    uint32_t        theme_id;     /* from th_register_theme */
    uint64_t        cursor_glyph; /* TH_NO_CURSOR if none */
} th_text_edit;

/* --- Writer & Reader Configuration and Opaque Handles --- */

typedef struct {
    uint8_t            session_id[16];     /* used when creating a new archive */
    int                zstd_level;         /* 0 = library default (3); 1..22 */
    size_t             max_gop_ram_bytes;  /* e.g., 16 * 1024 * 1024 */
    size_t             max_write_buf_bytes;/* e.g., 4 * 1024 * 1024 */
    const th_spool_io *spool;              /* optional spill sink */
} th_writer_cfg;

typedef struct {
    size_t             max_cache_bytes;    /* B-tree + decoded page + anchor cache budget */
    size_t             readahead_gops;     /* e.g., 2 */
    const th_spool_io *spool;              /* optional spool for oversized decoded beats */
} th_reader_cfg;

typedef struct th_writer th_writer;
typedef struct th_reader th_reader;
typedef struct th_state  th_state;

/* --- Canonical State Helper API --- */

th_status th_state_create(th_state **out, uint32_t cols, uint32_t rows);
void      th_state_destroy(th_state *s);
th_status th_state_clone(const th_state *src, th_state **out);
th_status th_state_get_dims(const th_state *s, uint32_t *cols_out, uint32_t *rows_out);
th_status th_state_get_active_buffer(const th_state *s, uint8_t *buf_out);
th_status th_state_get_cursor(const th_state *s, uint8_t buf, th_cursor *out);
th_status th_state_get_cell(const th_state *s, uint8_t buf, uint32_t row, uint32_t col, th_cell *out);
th_status th_state_get_row_meta(const th_state *s, uint8_t buf, uint32_t row, th_row_meta *out);

/* Diff helper: computes reversible transaction (including optional ROW_SHIFT hints) from before -> after */
th_status th_diff_states(const th_state *before, const th_state *after,
                         uint8_t event_kind, th_writer *w, uint64_t time_ns);

/* --- Writer API --- */

th_status th_writer_open(th_writer **out, const th_io *io, const th_writer_cfg *cfg);
th_status th_register_theme(th_writer *w, const th_theme *theme, uint32_t *theme_id_out);
th_status th_register_hyperlink(th_writer *w, const th_hyperlink *link, uint32_t *hyperlink_id_out);

th_status th_begin_run(th_writer *w, uint64_t time_ns, th_transport transport,
                       const char *term_model, size_t term_model_len, uint64_t *run_id_out);
th_status th_begin_logical_span(th_writer *w, uint64_t time_ns, uint64_t *span_id_out);
th_status th_begin_spatial_span(th_writer *w, uint64_t time_ns,
                                const th_state *initial, uint64_t *span_id_out);

th_status th_begin_line(th_writer *w, uint64_t time_ns, th_line_source source, uint64_t *line_id_out);
th_status th_edit_line(th_writer *w, uint64_t time_ns, uint64_t line_id, const th_text_edit *edit);
th_status th_end_line(th_writer *w, uint64_t time_ns, uint64_t line_id, th_line_ending ending);

th_status th_record_transaction(th_writer *w, uint64_t time_ns, const th_transaction *tx);
th_status th_advance_time(th_writer *w, uint64_t time_ns);

th_status th_end_span(th_writer *w, uint64_t time_ns);
th_status th_end_run(th_writer *w, uint64_t time_ns, th_exit_kind exit_kind, int32_t exit_value);

th_status th_flush(th_writer *w);
th_status th_commit(th_writer *w);
th_status th_sync(th_writer *w);
th_status th_writer_close(th_writer *w);

/* --- Reader, Playback, Reflow, and Export API --- */

typedef struct {
    uint64_t selected_time_ns;
    uint64_t run_id;
    uint64_t span_id;
    th_repr  representation;
    uint64_t gop_index;
    uint8_t  beat_index;
    uint32_t event_index;
    bool     is_live_uncommitted;
} th_seek_result;

typedef struct {
    uint64_t       line_id;
    uint64_t       version;
    uint64_t       run_id;
    uint64_t       span_id;
    uint64_t       first_ns;
    uint64_t       observed_ns;
    uint64_t       glyph_count;
    uint64_t       byte_length;
    uint64_t       cursor_glyph;
    th_line_source source;
    th_line_ending ending;
} th_line_info;

typedef int (*th_export_sink_fn)(void *ctx, const uint8_t *bytes, size_t len);

th_status th_reader_open(th_reader **out, const th_io *io, const th_reader_cfg *cfg);
th_status th_reader_open_live(th_reader **out, th_writer *live_writer, const th_reader_cfg *cfg);
th_status th_reader_refresh(th_reader *r);
void      th_reader_close(th_reader *r);

th_status th_seek_time(th_reader *r, uint64_t target_ns, th_seek_result *out);
th_status th_seek_boundary(th_reader *r, uint64_t span_id, uint64_t gop_index,
                           uint8_t beat_boundary, th_seek_result *out);
th_status th_step_event(th_reader *r, int direction /* +1 or -1 */,
                        uint8_t *effects_out, uint16_t *effect_count_out, th_seek_result *out);
th_status th_advance_playhead(th_reader *r, uint64_t wall_delta_ns,
                              double rate /* negative = reverse, e.g. -4.0, +1.0, +4.0 */,
                              bool *defer_presentation_out, th_seek_result *out);

/* Borrowed state valid until next mutating call on `r` */
th_status th_get_state(const th_reader *r, const th_state **state_out);

/* Logical scrollback & viewport reflow */
th_status th_get_line_version(th_reader *r, uint64_t line_id, uint64_t at_time_ns /* TH_NO_TIME=latest */,
                              th_line_info *info_out);
th_status th_read_line_glyphs(th_reader *r, uint64_t line_id, uint64_t version,
                              uint64_t start_glyph, size_t max_glyphs,
                              th_glyph *glyphs_out, size_t *count_out);
th_status th_layout_viewport(th_reader *r, uint64_t anchor_line_id, uint64_t anchor_glyph,
                             uint32_t width, uint32_t height, uint64_t at_time_ns,
                             th_state *viewport_out);

/* Exports */
th_status th_export_text(th_reader *r, uint64_t start_ns, uint64_t end_ns,
                         bool include_timestamps, th_export_sink_fn sink, void *sink_ctx);
th_status th_export_ansi(th_reader *r, uint64_t start_ns, uint64_t end_ns,
                         bool resolve_palette_to_rgb, bool include_timestamps,
                         th_export_sink_fn sink, void *sink_ctx);
th_status th_export_snapshot(th_reader *r, bool ansi_formatted,
                             th_export_sink_fn sink, void *sink_ctx);

#ifdef __cplusplus
}
#endif
#endif /* TH_H */
```

</details>

---

## 18. Rust Implementation Mapping Rules

A native Rust crate implementing this specification MUST observe:

1. **Explicit little-endian wire encoding:** Use `to_le_bytes()` / `from_le_bytes()` for every integer; never cast `#[repr(C)]` struct pointers to byte slices.
2. **Checked integer arithmetic:** Use `u128` for `(2 * i + 1) * D / (2 * N)` sub-beat interpolation and `checked_add` / `checked_mul` on all untrusted lengths, offsets, and piece-tree byte/glyph sums.
3. **Zstandard bindings (`zstd-safe`):** Reuse thread-local or handle-owned `CCtx` and `DCtx` instances, invoking `ref_prefix_advanced(prefix, DictContentType::RawContent)` per page and setting `DParameter::WindowLogMax(23)`.
4. **Thread safety:** `Reader` implements `Send` (owning its decoded working set and immutable `Arc`-shared read-only I/O backend); `Writer` implements `Send` with exclusive `&mut self` mutation methods.

---

## 19. Required Conformance Suite and Build Order

### 19.1 Conformance Verification Matrix

1. **Uniform 33-Byte Cell & Reversibility:** Verify $\operatorname{undo}(\operatorname{apply}(S, E), E) = S$ across empty $\leftrightarrow$ ASCII $\leftrightarrow$ 3-byte Braille $\leftrightarrow$ 2-column CJK (all 33-byte `KEY_XOR`), $>4$-byte emoji ZWJ sequences (`KEY_REPLACE`), `ROW_SHIFT` up/down across partial `DECSTBM` margins and full screens, alternate-screen switches, and shrink/grow resizes restoring cropped cells.
2. **Coding-Agent Fake-Damage Benchmark:** Replay 1,000 simulated `DECSET 2026` clear-and-redraw bursts (40 rows cleared and rewritten identically, 1 Braille spinner changing every 4th burst). Verify exactly 750 bursts produce **zero** journal entries and 250 bursts produce 1-key 33-byte `KEY_XOR` transactions with zero blank intermediate states.
3. **Boundary & Index Edge Cases:** Test events at `0 ns`, `62.5 ms`, and `1.0 s`; shortened GOPs ending mid-beat, on an exact beat boundary, on an exact 1-second boundary, and after idle beats; zero-duration spatial spans; and seeking to `span.start_ns` after `th_end_span` has closed the span (confirming `GOP 0` is not shadowed in `Spatial timeline`).
4. **Symmetric Sync Hold:** Split a `DECSET 2026` transaction across beat `3` (`sync_hold`) and beat `4` (`sync_release`); verify both forward and reverse $1\times$ playback suppress tearing across the boundary.
5. **Logical Piece-Tree & Reflow:** Interleave two open partial lines (`stdout` and `stderr`), perform 10,000 `\r` progress revisions (verifying $O(\log N)$ B-tree `auxiliary` lookup without slab decompression), test single lines $> 1\text{ MiB}$, verify OSC 8 round-trip export, and verify width reflow + height backfill into a `SPATIAL` span without line duplication.
6. **Cross-Language Archive Fuzzing:** Verify C11 and Rust readers produce bit-identical states and exports on archives written by the other at Zstandard levels `1`, `3`, and `19`, and cleanly return `TH_ERR_CORRUPT` (never panicking or reading out-of-bounds) on truncated tails, bit-flipped CRCs, cyclic offsets, and `windowLog > 23` frames.

### 19.2 Implementation Sequence

1. **Phase 1:** Canonical `th_state`, 33-byte `Cell`, spatial blank normalization, `KEY_XOR`/`KEY_REPLACE`/`ROW_SHIFT` apply/undo, and `th_record_transaction` no-op stripper.
2. **Phase 2:** `SIDECAR_SLAB` packer, `TEXT_BYTES`, deduplicated `THEME`/`HYPERLINK`, immutable balanced piece-trees, and reflow/backfill engine.
3. **Phase 3:** `THST0001` / `THR1` container I/O, `CRC-32C`, Zstandard codec with $L' \,\|\, R'$ raw prefix conditioning, copy-on-write B-trees, and `THEND001` crash recovery.
4. **Phase 4:** 16-beat GOP builder, boundary patch accumulator, `th_spool_io` spill path, and variable-rate bidirectional playback scheduler.
5. **Phase 5:** Host integration adapter and real-workload corpus benchmarking.

---

<details>
<summary><strong>Appendix A (Informative): Host Adapter Guide for <code>backmux</code> &amp; <code>libvterm</code></strong></summary>

This appendix describes how `backmux` (`src/console/broker.c`) connects to `libth` without coupling `libth` to `backmux` internals:

1. **Lightweight vs. Brokered Processes:** Processes tracked solely by `PID`/`PGID`/`boot_id` without a broker do not instantiate `libth`. Brokered console (`PIPE`) and terminal (`PTY`) runs instantiate one `th_writer` per session record (`<id>.thst`), preserving session continuity across `tty-wanted` PTY redials via `th_begin_run`.
2. **`libvterm` Hook Placement:**
   - Set `vterm_screen_set_damage_merge(screen, VTERM_DAMAGE_CELL)` (or intercept `scrollrect` + per-read dirty row tracking) rather than `VTERM_DAMAGE_SCREEN`.
   - Snapshot pre-read touched cells/rows at the start of each `read()` buffer from the PTY master (or when `CSI ? 2026 h` begins).
   - Intercept `scrollrect` callbacks to emit `TH_OP_ROW_SHIFT` records for pure vertical shifts (`left_col == 0`, `right_col == cols`), recording evicted top/bottom rows before `libvterm` overwrites them.
   - At the end of the `read()` buffer (or upon `CSI ? 2026 l`), emit one net `th_transaction` via `th_record_transaction`. Zero-effect agent repaints automatically evaporate.
3. **Shell (`LOGICAL`) vs. TUI (`SPATIAL`) Switching:**
   - Start `PIPE` runs and primary-screen `PTY` shells in a `LOGICAL` span (`th_begin_logical_span`), mapping soft-wrapped rows from the wrapper into `th_edit_line` / `th_end_line` calls.
   - When the application enables the alternate screen (`?1049h`) or emits full-screen cursor addressing in `PTY` mode, call `th_end_span` and `th_begin_spatial_span` with the current `th_state` (carrying `logical_line_id` metadata on primary-buffer rows). When `?1049l` returns to the primary prompt, switch back to a `LOGICAL` span.
4. **PTY Resize Backfill:** When an attached client sends `RESIZE` during a `LOGICAL` shell span, call `th_layout_viewport` to reconstruct and backfill the broker’s `libvterm` primary grid at the new `(cols, rows)` before forwarding `TIOCSWINSZ` (`SIGWINCH`) to the slave PTY.

</details>

---

## Amendments

The text above is the specification as it stood on 2026-11-27, unchanged.
What follows was decided or found afterwards. Where an amendment and the text
above disagree, the amendment holds. Each says whether it is decided; lines
marked **(filled in)** are details chosen so the rule gives one answer, and
are not confirmed.

### A1. A cleared screen that is drawn over at once is not recorded

Decided, 2026-11-28. Limited to cleared screens, 2026-12-02. Amends §2 (the fidelity table) and §6.3. Built in
`sweep.rs`, and applied when a second is sealed (`beats.rs`).

Why: a program that clears the screen and draws it again shows a blank for
about a millisecond. When the clear and the redraw fall on two sides of a
beat, the blank is recorded as a change, and when a full capture lands on it
the capture is a blank screen. Neither was seen by anyone.

The rule applies only to a cleared screen: a buffer in which no cell shows
anything. A cell that goes blank while other cells still show something is
content, like any other character, and is recorded as it is. Why: text that
scrolls or is rewritten in place puts blanks where letters were. Leaving
those blanks out keeps a letter of one frame between the words of another,
and the recorded screen is a mixture of frames that was never shown.

On a beat, for each cell that a transaction left blank when that transaction
left the screen cleared:

1. Look at the next beat. If it writes nothing to that cell, the blank is
   real and stays.
2. If it writes to the cell, take that write: it moves to the blank's place
   and leaves the next beat. It is moved, not copied.
3. Look back at what the cell held before the blank. If that is the same as
   what was taken, nothing happened: drop the blank and the write, and the
   earlier content stays where it is. If it is different, keep what was
   taken: one change from the old content to the new.

On a full capture of a cleared screen, for each cell: steps 1 and 2 only. There is no look
back, because a capture stores every cell whether it changed or not, so there
is nothing to decide.

The same holds inside one beat: a cell of a cleared screen that is written
again within the beat loses the blank.

Worked example: the screen is full of 3s; the program clears it and
fills it with 4s; the capture lands on the blank. The capture takes the 4s
from the next beat and holds 4s. The last beat before the capture must land
on the capture, so its change becomes 3 to 4. Had the program drawn 3s again,
that change would be 3 to 3, which the filter of §6.3 already drops.

- **(filled in)** "The write" is the first write of a non-blank value to that
  cell in the next beat.
- **(filled in)** Not across a scroll that moves the cell between the blank
  and the write: the same exception §6.3 makes for merging.
- The cost: redrawn content can appear in the recording up to one beat
  (62.5 ms) before it appeared on screen.
- A cell still blank at the end of the beat after the one that blanked it
  is kept. So a blank is dropped only when it lasted less than two beats
  (125 ms). Text that blinks, or a line cleared for a moment before the same
  message returns, was seen and stays.
- Because a capture does not look back, a cell of a cleared screen in a
  capture that is written in the next beat is shown filled in the capture whenever it
  went blank, even long before. What the capture took is recorded as the
  last transaction before it, so that replaying the second lands exactly on
  its capture.

### A2. A second is sealed a couple of seconds after it ends

Decided, 2026-11-28. Amends §9.1. Built in `beats.rs`.

Why: the sweep of A1 needs the next beat in memory, and holding more than
the minimum keeps the sweep simple. The memory is small for almost every
program; §9.2's budget and spool cover the rest.

What it costs: a crash loses up to that much of a spatial recording, and the
newest seconds can only be read from the writer (`th_reader_open_live`), not
from the file. **(filled in)** The delay is two seconds unless the host
sets another (`DEFAULT_SEAL_DELAY_NS`), and at least one beat, which is what
the sweep needs.

### A3. Not adopted: comparing after a quiet gap

Decided, 2026-11-28. A proposal to wait for a short silence before working out
what a burst changed, so that a clear and its redraw arriving in two reads
would count as one. Refused: a program that writes steadily never leaves a
gap, so every change would be held to the cap and the order of changes inside
a beat, which slow motion plays, would be lost. §6.3 stands: one transaction
per read, and held across reads only while the program holds a synchronized
update.

### A4. What the host keeps beside the archive (backmux)

The broker records compressed output beside the archive. `backmux logs`
decodes the captured bytes, and the archive supplies logical lines and
screen history. A process launched without a broker writes plain output
that ordinary file tools can read directly.

### A5. Gaps found while building phase 1

Found, 2026-11-28.

1. `th.h` (§17) can create, copy and read a `th_state` but has no call that
   sets anything in one, so a C host cannot build the states it compares.
   The crate has the setters (`state.rs`); the header needs them when the C
   interface is written.
2. The values of a new state are not defined. The crate uses zero for all of
   them: the library cannot know the host terminal's palette or modes, and a
   guess would be recorded as if observed.
3. §5.7 does not say what an empty cell or a continuation may hold. The
   crate requires no text in either, and some text in a leading cell, so
   that one cell has one encoding.
4. §5.7 invariant 3 says a blank on a spatial row MUST be in normal form;
   §6.3 normalizes only cells a transaction touches. The crate also
   normalizes the cells of a row at the moment the row becomes spatial, so
   the invariant holds for the row.
5. §5.7 invariant 2 (the two halves of a wide glyph change together) is not
   checked yet.
6. The format has no track for input. The design records what was typed
   as well as what was drawn, as annotation that is never replayed.
7. The review of 2026-11-27 left nine findings open: logs exported from the
   archive are regenerated, not the original bytes; an idle full-screen
   program writes a full capture every second (about 450 KB at 120 by 40
   before compression); A.4's backfill needs libvterm's `sb_popline` and
   reflow switch; how often to commit for readers in other processes;
   seeking into the second still open; two meanings of `ending` mixed in
   §15.1; "byte-compatible" writers cannot be promised with zstd; a scroll
   makes a beat patch large; and three smaller points in the appendix.

### A6. Two rules the writer follows that the text above leaves open

Found, 2026-11-28, both from the review of 2026-11-27 (findings 2 and 4).
**(filled in)**: neither is confirmed.

- **A second in which nothing was recorded has no record.** The text above
  would write a record of about 460 bytes for every second a terminal is
  open, changing or not. A seek into such a second lands on the last second
  written before it and takes its closing capture, which is the screen
  until something is recorded again (§13.3 gains this one clause). A second
  that ends as it began but had transactions (a bell, or a change undone
  within it) is written, and shares one capture for both ends.
- **The writer commits each time it writes a second.** A reader in another
  process then sees a second as soon as it is whole, and a crash costs no
  second already sealed.

### A7. Measured: a full capture every second is most of an archive

Found, 2026-11-28. Not a change: a finding that needs a decision.

Measured with `tests/measure.rs` on a 120 by 40 screen of text, zstd level
3, for 60 seconds:

| Workload | Bytes a second |
| --- | --- |
| A spinner stepping ten times a second | 25,314 |
| The same, with the whole screen cleared and redrawn every burst | 25,314 |
| A spinner and a line of new text each second | 26,111 |

- The filter does its work: redrawing the whole screen every burst costs
  not one byte more.
- Nearly all of the cost is the full capture written at the end of every
  second in which anything changed: 458,519 bytes, about 20 KB compressed.
  A terminal with a spinner is about 91 MB an hour. A real store held one
  raw log of 450 MB after 37 hours, about 12 MB an hour, so for that
  workload the archive as specified is larger than the raw bytes it
  replaces.
- Compressed against the capture before it (which §11.2 does not do), the
  same capture is 6,091 bytes.

Options considered before adopting configurable keyframes:

1. Keep a full capture only every so many seconds, and in between let a
   second's closing capture be "the last full capture, plus the patches
   since". The patches are already written, so the seconds in between cost
   only their changes. A seek applies more patches: sixteen per second
   since the last full capture.
2. Compress each capture against the one before it. Smaller change to the
   format, about a third of the size today, and a capture can then only be
   read by reading the ones before it back to the last independent one.
3. Leave the format and lengthen the time between captures where the
   screen changes little.

### A8. The host adapter as built (backmux)

Found, 2026-11-29. Amends Appendix A and §17. Lines marked **(filled in)**
are not confirmed.

- The archive is `<id>.thst` beside the log. As first built every span was
  spatial and only a program on a PTY had one; A9 replaces that: the
  primary screen is recorded as lines, and programs on pipes are recorded.
- One transaction for every read from the terminal (A3). The adapter keeps
  one state, sets the cells that changed since the read before, and libth
  records the difference from the writer's own screen.
- **(filled in)** `th_diff_states` takes a null `before`, meaning the
  writer's own screen. Why: with two states the host copies the whole screen
  for every read.
- **(filled in)** After 100,000 changed cells in one second, the rest of that
  second is recorded once a beat and not once a read. Why: a second's changes
  are held in memory for two more seconds (A2) and the spool is not built; a
  program pouring text changes the whole screen on every read. What is given
  up is the order of changes inside a beat, during a flood nobody can read.
- **(filled in)** `th_reader_time_range` says when an archive's first run
  began and the moment up to which it is whole. §17 has no call that says
  how long a recording is.
- Every row is marked `TH_ROW_SPATIAL` by the host (`th_state_set_row_meta`),
  which is what makes an erased cell and a plain space one value (§5.7).
- A run's times are the wall clock at the moment its recording began plus a
  steady clock since, and a relaunch begins no earlier than the archive
  already reaches. Why not the wall clock throughout: it is set back while
  programs run (measured under WSL: 2.8 s back within 8 s), and a time held
  still so that it never goes back puts seconds of changes on one instant.
- Not recorded: the palette, the mouse and keyboard modes, the bell, and the
  terminal's model (the broker does not know what `TERM` the program reads).
  Synchronized updates (`DECSET 2026`) are not held across reads: the
  broker's screen does not track that mode.
- Playback in backmux (`src/console/mux_play.c`) reads the archive from
  another process than the one writing it: it opens the file read-only,
  refreshes twice a second, and seeks to the playhead for every frame. The
  newest seconds, still in the writer's memory (A2), cannot be played until
  they are written. `th_step_event` and `th_advance_playhead` are not built,
  so each frame is a seek from the nearest capture: about a fifth of one
  core for a busy 160 by 50 recording at real time.
- Measured on a 120 by 40 terminal: a shell printing 400,000 lines takes
  1.40 s recorded and 1.20 s unrecorded; the broker's memory reached 27 MB;
  the archive is 252 KB beside a raw log of 3,016 KB.

### A9. Logical text as built, and the host adapter for it (backmux)

Built, 2026-11-29. Amends §7, §8, §17 and Appendix A. Lines marked
**(filled in)** are not confirmed.

Phase 2 is built: `text.rs` (the piece-tree and the sidecar records),
`lines.rs` (the writer: logical spans, lines, versions, themes,
hyperlinks, and the flush that writes them as slabs), `layout.rs` (the
reader: a line as of a moment, its glyphs, and the viewport of §8),
`ffi_lines.rs` (the §17 calls). Conformance item 5 is `tests/lines.rs`:
two open lines at once, ten thousand revisions found by time from the
index, a line over a mebibyte, and reflow at two widths. Not yet in it:
the OSC 8 export (the exports are not built) and backfill into a spatial
span (Appendix A item 4 is not built).

- **(filled in)** Two versions of a line at one instant are one. Why: a
  reader asks for a line as of a moment, and of two versions at one moment
  it can only ever get the second; a line printed whole in one read would
  otherwise cost three versions (begun, written, ended) in both indexes.
  Version numbers stay without gaps.
- **(filled in)** A logical span's record goes into the spatial timeline as
  a spatial span's does, so a seek to a moment inside it finds it (§13.3
  already checks the span's representation).
- **(filled in)** In a logical span a commit makes the archive whole up to
  the last moment the writer was told: every line is written by then.
- **(filled in)** `th_seek_time` into a logical span reports
  `TH_REPR_LOGICAL` and leaves the last screen as it was: the caller lays
  the lines out at the size it draws.
- **(filled in)** `th_layout_viewport` with anchor line 0 puts the newest
  line's last row at the bottom, as a console shows its end, and starts at
  the top when there are fewer rows than that; any other anchor is the line
  whose row holding `anchor_glyph` is the top row. §17 does not say where
  the anchor goes; a player needs both.
- **(filled in)** Two calls §17 lacks: `th_reader_line_range` (the first
  and last line held) and `th_line_rows` (where each row of a line starts
  at a width). Why: a scrollback that reflows scrolls a row at a time and
  draws its position, and needs both.
- **(filled in)** The writer keeps the latest 4,096 ended lines editable in
  memory; `th_edit_line` on an older one returns `TH_ERR_NOT_FOUND`. Why: a
  program can go back up its screen and rewrite a line it ended, and a
  screen is far fewer lines than that.
- **(filled in)** `th_end_run` ends every line still open with ending 2.
- A writer reopening an archive reads back its themes and hyperlinks, so a
  relaunch reuses their ids (§7.2's deduplication is across the session).

The host adapter (backmux, `src/console/record.c` and `record_text.c`):

- Item 1: programs on pipes are recorded, as lines with source 0 (merged):
  their stdout and stderr share one pipe (`src/term/spawn.c`), so they are
  not told apart. Separate pipes are not built.
- Item 2: libvterm's push-line and move-rect callbacks
  (`src/screen/screen_hooks.c`) tell the adapter when rows move and give
  each row that scrolls off with its last content, so a line that went by
  within one read is recorded whole. Damage merging is not used: after
  every read the adapter compares the screen with the one before.
- Item 3: the switch is on the alternate screen only. Full-screen cursor
  addressing on the primary screen is not detected; such a program is
  recorded as lines. The primary buffer's rows in a spatial span are marked
  `TH_ROW_SPATIAL`, not with their line ids (§8.3's continuity comes with
  item 4).
- **(filled in)** How rows become lines: a row that soft-wraps from the row
  above is the same line; a line ends when the cursor has gone below it or
  when it scrolls off. A line whose rows all go blank keeps its text and
  its rows for two beats, and is the same line if drawn over by then (A1's
  reasoning); still blank after, it ends. A row rewritten so that neither
  its first nor its last glyph is left (a screen cleared and a prompt drawn
  where output was) ends the old line and begins a new one, so the old
  text stays in the scrollback.
- **(filled in)** The adapter commits once output pauses for 300 ms, but no
  sooner than a second after its last commit, at least every five seconds
  while output never pauses, after 2,000 new lines, and at once when the
  workspace asks (it does before it reads). Why: each commit rewrites the
  end of both line indexes (§13), uncompressed; measured, a spinner redrawn
  ten times a second and committed at every pause grew its archive 150 MB
  an hour, and 8 MB an hour paced so.
- Measured, 2026-11-29: a shell printing 400,000 short lines makes an
  archive of 33 MB beside a log of 3 MB. Most of it is the two line
  indexes: §13.2 indexes every line version in both, at 32 bytes an entry,
  and §13.1's index nodes are not compressed. A finding for a decision, as
  A7 is: the text itself compresses to a small part of that.
- Item 4 is not built. After a change of width the adapter ends the lines
  on screen and records rows again only as they change.
- The budget of A8 (100,000 changed cells a second) applies to spatial
  spans only.

### A10. Configurable keyframes and sparse beat groups

This amendment replaces the fixed keyframe cadence and beat table in §§4,
10, and 12.3. Spatial spans still use 16 beats per second. The writer
accepts keyframe intervals of 1, 2, 4, 8, or 16 seconds. The default is 1.

- The first changed beat after the interval elapses ends a group with a
  keyframe. A resize ends a group with a keyframe on its recorded beat.
  Each keyframe resets the interval. Resizing keeps the span's beat clock.
- The writer seals and commits groups on the existing second schedule.
  Groups may end within a second at a keyframe. A second without changes
  or effects has no group. Within a group, beats without a journal have
  no slot. A journal can preserve effects or changes whose net patch is
  empty. The terminal renders the cursor's blink phase from cursor metadata.
- The sparse group payload uses the six `u64` header fields from §12.3.
  A zero right anchor offset means the group ends without a keyframe.
  A seventh `u64` points to the preceding group with patches since the
  left keyframe, or is zero. Each slot contains an ascending `u8` beat
  offset and the three `u64` fields from the old beat table. The reader
  also accepts the original 432-byte payload.
- A seek uses the spatial index to find the group at or before the time.
  It can replay from the preceding keyframe or undo patches from a nearby
  committed keyframe. A seek into an idle gap holds the last state. At the
  16-second setting, the preceding keyframe is at most 255 patches away
  from a beat boundary that needs reconstruction.
- New patches and journals use independent components with component flag
  `1` and both prefix offsets set to zero. Readers still support the older
  anchor prefixes.

### A11. Commit visibility and recovery

The writer publishes complete groups and index roots with a commit record
and locator. A reader checks group, index, component, and page records
when it uses them. If a spatial seek finds a damaged record under a valid
locator, the reader tries an earlier commit and clamps the seek to its end.
The reader does not retry the rejected commit on refresh until a newer
commit appears. A writer reopening the file reclaims only bytes past the
latest valid locator, so readers of an earlier commit keep their offsets.

Publication does not call `fsync`. A host can request a durability barrier
with `th_sync`. Recovery can find earlier intact data after a torn write.

### Status of the build (§19.2)

| Phase | What | State |
| --- | --- | --- |
| 1 | State, 33-byte cell, blank normal form, the three changes, the filter | Built; tests in `tests/` |
| 2 | Logical text, piece-trees, reflow | Built (`text.rs`, `lines.rs`, `layout.rs`); tests in `tests/lines.rs`; see A9. Backfill into a spatial span is not built |
| 3 | File header, record frame, CRC-32C, commit and crash recovery | Built (`record.rs`, `commit.rs`, `crc.rs`, `io.rs`); tests in `tests/container.rs` |
| 3 | Pages and components, including legacy anchor prefixes | Built (`component.rs`). See A10 and `tests/pages.rs`. |
| 3 | The copy-on-write B-tree the four indexes are made of | Built (`btree.rs`); tests in `tests/indexes.rs` |
| 4 | Beats and seconds in memory, patches, A1 and A2 | Built (`beats.rs`, `sweep.rs`); tests in `tests/beats.rs` |
| 3, 4 | The writer and reader for spatial spans: runs, spans, seconds on disk, seeking to a moment | Built (`writer.rs`, `reader.rs`, `gop.rs`); tests in `tests/archive.rs` |
| 4 | The spool for a second larger than its memory budget; the playback scheduler | Not built |
| 5 | The host adapter in backmux | Built for screens and lines (`src/console/record.c`, `record_text.c`); see A8, A9. Resize backfill (Appendix A item 4) is not built. Tests in backmux's `tests/test_record.sh` |
| | The C interface (`th.h`) | Built for what exists above (`src/ffi.rs`, `src/ffi_lines.rs`, `include/th.h`); tests in `tests/ffi.rs`. The header lists what §17 names that is not in it |
