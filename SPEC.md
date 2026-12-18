# Terminal History Library (`libth`) — Implementation Specification v1

This document specifies a standalone library and portable binary archive format (`THST0001`) for unlimited persistent scrollback, width-independent logical text reflow, historical viewport backfill, fake-damage suppression, reversible terminal state recording, bidirectional variable-rate VCR playback, and paged Zstandard compression.

It is designed for deterministic, byte-compatible implementation in **C11 or Rust**, with zero dependency on any specific multiplexer, terminal emulator, or event loop.

**Status:** Complete v1 implementation contract. All constants, record schemas, state machines, seek formulas, validation bounds, and public API types below are normative for version 1.

---

## 1. Purpose and Ownership

`libth` provides:

- **Logical history:** Unlimited, persistent text scrollback with 24-bit styles, indexed color themes, OSC 8 hyperlinks, partial-line revisions, and nanosecond timestamps.
- **Reflow and backfill:** Deterministic soft-wrap unwrapping, arbitrary-width reflow, and historical row backfill when a shell or console viewport grows.
- **Spatial recording:** Sixteen beats per second, beat journals stored in groups, and configurable keyframes. See A10 and A12 for the group format and seek bounds.
- **Fake-damage suppression:** Elimination of zero-effect/idempotent TUI redraws and transient blanking frames produced by modern CLI frameworks and AI coding agents.
- **Reversible mutations:** Compact fixed-size 33-byte cell XOR deltas, arbitrary-length replacements, and $O(\text{columns})$ vertical scroll primitives supporting exact forward and reverse stepping.
- **Compression:** Zstandard-compressed pages, each compressed on its own.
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
| Paged Zstandard compression | | Yes |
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
- `1 = SPATIAL` (terminal grids, configurable keyframes, and reversible beat journals)

Transport never dictates representation: a `PTY`-backed interactive shell may record in `LOGICAL` mode until an application enters the alternate screen (`?1049h`), at which point the host closes the `LOGICAL` span and opens a `SPATIAL` span within the same `RUN`. Conversely, a `PIPE`-backed process emitting ANSI cursor movements may be recorded in `SPATIAL` mode.

---

## 2. Fidelity Contract

“Lossless” in version 1 has the following exact meaning:

| Information | Preservation Guarantee |
|---|---|
| Logical text, styles, palettes, and OSC 8 hyperlinks | Exact |
| Logical-line revisions and their observed order | Exact |
| Net terminal state change across each host sample (A14) | Exact |
| Transaction order within each `62.5 ms` beat | Exact |
| Changes between two host samples, and their order | Merged into one net change (A14) |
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

### 4.2 Per-Beat Representations

Each occupied beat in a sealed GOP has two representations:

1. **Beat patch (in memory only):** Net sorted key-value difference between $S_{g,b}$ and $S_{g,b+1}$ (§6.4). The writer uses it to build a checkpoint's capture. Version 3 does not store it (A12).
2. **Beat journal (stored):** Exact sequence of atomic transactions within beat $b$, preserving transient sub-beat animations ($A \rightarrow B \rightarrow A$), scroll steps, and bell effects for $1\times$ playback, slow-motion, single-stepping, and reverse playback. Applying a beat's journal to $S_{g,b}$ gives $S_{g,b+1}$, and undoing it gives $S_{g,b}$ back, so the journals alone reach every beat boundary from a checkpoint (§10.1). The journals of a GOP, or of the GOPs between two checkpoints, are stored together in one `BEAT_GROUP` component (§6.2).

---

## 5. Canonical Terminal State Schema

### 5.1 Primitive Binary Encoding Rules

Unless explicitly noted otherwise:

- All integers (`u8`, `u16`, `u32`, `u64`, `i32`) are little-endian; signed integers use two’s complement.
- Structs and arrays are serialized field-by-field with **zero padding bytes**.
- UTF-8 strings carry no NUL terminator.
- `blob`: `length:u32` followed by `length` raw bytes.
- `optional_blob`: `present:u8` (`0` or `1`), followed by a `blob` iff `present == 1`.
- `varint`: an unsigned LEB128 number, at most 10 bytes: seven bits a byte, low bits first, bit 7 set on every byte but the last. A reader MUST reject one longer than 10 bytes or past 64 bits (A15).
- `zigzag(v)`: a signed number as an unsigned one, `(v << 1) ^ (v >> 63)`, so that small numbers of either sign stay small (A15).
- File offsets are `u64`; `0` means absent.
- `slab_ref`: a `u64` encoding `((component_file_offset << 16) | intra_page_offset)`, where `component_file_offset` ($32 \le \text{offset} < 2^{48}$) points to a single-page `SIDECAR_SLAB` `COMPONENT` record and `intra_page_offset` ($0 \le \text{offset} < 65{,}536$) is the byte offset inside that slab’s uncompressed payload. `0` means absent.

### 5.2 State Map (`STATE_ANCHOR` Payload)

A canonical state image is a sorted map of the keys in §5.3. A `STATE_ANCHOR` component stores it starting at byte `0`: every entry but the cells (`kind = 3`) as a key-value list, then all the cells in three planes.

```text
entry_count:u32
entries[entry_count]:       // every key but kind = 3, strictly increasing
    key:Key                 // 10 bytes
    value:blob              // 4-byte length + payload bytes
shapes:u8[2 * rows * columns]
styles:Style[...]           // one per cell whose shape has bit 5 set
texts[...]:                 // one per cell whose shape has bit 6 set
    text_len:u16            // 1..=4096
    text:u8[text_len]
```

`columns` and `rows` come from the dimensions entry (`kind = 0`, `index = 0`), which MUST be present. Cells follow key order: buffer `0`, then buffer `1`; within a buffer, row by row, left to right. Each plane lists its cells in that order.

Shape byte of a cell (§5.7):

| Bits | Field |
|---:|---|
| 0–1 | `role` |
| 2–3 | `width` |
| 4 | `meaningful` |
| 5 | Styled: the cell's `Style` is not the default (all 24 bytes zero) and is in `styles` |
| 6 | Has text: `text_len > 0`, and the text is in `texts` |
| 7 | MUST be `0` |

A cell has one encoding: bit 5 is set iff the style is not the default, and bit 6 iff the text is not empty. A reader MUST reject an anchor with a cell given as an entry, a set bit 7, a default style marked styled, empty text marked as text, or bytes left over. Readers rebuild each cell's §5.7 value from its shape, style, and text, and validate the resulting state (§5.9).

Why planes: a screen is mostly blank cells and a few styles. Runs of alike shape and style bytes compress about ten times smaller than the same cells as 47-byte key-value entries, each with its own key.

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

A change is one of three records, numbered by `op`. Each has the fields below. A journal stores the fields of a transaction's changes in planes, each field beside its own kind (§6.2, A15).

#### `op = 0`: `KEY_XOR`
Valid when `key` exists in both `before` and `after` states with equal serialized length `length > 0` and `delta` contains at least one nonzero byte:

```text
key:Key
length                      // > 0
delta:u8[length]            // before[i] XOR after[i]
```

Both `apply` and `undo` XOR the existing value in place with `delta`.

#### `op = 1`: `KEY_REPLACE`
Used when `key` is created (`before.present=0`), deleted (`after.present=0`), or changes byte length (`before != after`):

```text
key:Key
before:optional bytes       // absent when the key is created
after:optional bytes        // absent when the key is deleted
```

`apply` writes `after` (or removes `key` if `after.present == 0`); `undo` restores `before` (or removes `key` if `before.present == 0`).

#### `op = 2`: `ROW_SHIFT` (Valid in beat journals only)
Encodes a vertical scroll inside `[top_row, bottom_row]` of `buffer` in $O(\text{columns})$ space:

```text
buffer:u8                   // 0 or 1
top_row:u32
bottom_row:u32              // top_row <= bottom_row < rows
delta_rows:i32              // nonzero; 1 <= abs(delta_rows) <= (bottom_row - top_row + 1)
columns:u32                 // > 0; MUST equal the state's columns
evicted_entries[k * (columns + 1)]:
    value                   // the key is implied (below)
inserted_entries[k * (columns + 1)]:
    value
```

Each list holds whole rows, so its keys are implied and not stored (A15): the metadata (`kind = 2`) of each of its rows in increasing row order, then the cells (`kind = 3`) of each row, row by row, left to right. `evicted_entries` are the rows `apply` removes and `inserted_entries` the rows it adds, below.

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

`evicted_entries` and `inserted_entries` each supply complete row metadata + `columns` cells for each evicted or inserted row, in key order.

### 6.2 Beat Journals, `BEAT_GROUP`, and Atomic Transactions

A `BEAT_GROUP` (`component_kind = 3`) payload holds the journals of one or more consecutive `GOP` records of one span. Each `GOP` record's journals begin at its `group_at` byte: one `blob` (a `u32` length, then the bytes) for each of its beats that has a journal, in increasing beat order. Each journal is (A15):

```text
event_count:u32             // > 0; MUST equal the GOP slot's event_count
transactions[event_count]:
    observation_ordinal:u64
    event_kind:u8           // 0=update, 1=resize, 2=buffer_switch, 3=viewport_reconstruct
    change_count:u32
    ops:u8[change_count]    // each 0 (KEY_XOR), 1 (KEY_REPLACE) or 2 (ROW_SHIFT)
    keys[...]:              // one for each KEY_XOR and KEY_REPLACE, in change order
        kind:u8
        buffer:u8
        index_step:varint   // zigzag(index - index of the key before it in
                            // this transaction, or 0 for the first)
    shifts[...]:            // for each op 2, in change order:
        buffer:u8           //   the ROW_SHIFT's fields (§6.1) before its entries
        top_row:u32
        bottom_row:u32
        delta_rows:i32
        columns:u32
    lengths[...]:           // in change order:
                            //   KEY_XOR: length:varint (> 0)
                            //   KEY_REPLACE: before:varint, after:varint
                            //     (0 = absent, else the length plus 1)
                            //   ROW_SHIFT: length:varint of each evicted
                            //     entry, then of each inserted entry
    values[...]:            // in change order: a KEY_XOR's delta; a
                            // KEY_REPLACE's before bytes, then its after
                            // bytes; a ROW_SHIFT's evicted values, then its
                            // inserted values
    effect_count:u16
    effects[effect_count]:u8 // 0 = bell, 1 = sync_hold, 2 = sync_release
```

A reader MUST reject a journal whose planes do not account for exactly its bytes, a `KEY_XOR` whose delta is all zero bytes, and a `KEY_REPLACE` whose `before` and `after` are the same.

To undo a transaction, apply the inverse of `changes[i]` in reverse order (`i = change_count - 1` down to `0`).

### 6.3 Fake-Damage and Idempotent Redraw Suppression

To prevent storage bloat and blank-screen playback flicker when TUI frameworks clear and redraw identical content:

1. **Host Sampling & Synchronized Output (A14):**
   - The host keeps its own time. It records the screen at most once per sample interval, half a beat (`31.25 ms`) by default or one beat (`62.5 ms`). Output from the PTY/pipe marks the interval it arrives in; once that interval has passed, the host emits **one** net transaction from the state it last recorded to the state then. The transaction begins with a `ROW_SHIFT` when one saves cells: one the terminal performed, or one that motion search finds where a program drew its rows again a few rows higher or lower (A15). A resize is recorded when it happens.
   - When `CSI ? 2026 h` (Synchronized Output) is active, the host waits for `CSI ? 2026 l`, or for `1 s`, before it records, so a half-drawn frame is not recorded. Backmux does not emit the `sync_hold` and `sync_release` effects.
2. **Mandatory Library No-Op Filtering (`th_record_transaction`):**
   - Apply spatial blank normalization (§5.7) to all touched spatial cells.
   - Strip every `KEY_XOR` whose `delta` bytes are all `0x00` and every `KEY_REPLACE` where `before` and `after` are identical.
   - Collapse consecutive `KEY_XOR`/`KEY_REPLACE` edits to the same `Key` within a transaction (when not separated by a `ROW_SHIFT` affecting that key) into a single net change; if the net change equals the pre-transaction value, omit the key completely.
   - **Silent Drop Rule:** If `change_count == 0` and `effect_count == 0` after filtering, `th_record_transaction` MUST return `TH_OK` without allocating an `observation_ordinal`, appending to the journal, or incrementing `event_count`.

### 6.4 Beat Patch (In Memory)

A beat patch is the net difference from $S_{g,b}$ to $S_{g,b+1}$: changes with `op` in `{0, 1}` only, strictly sorted by `Key`. Every key whose value at $S_{g,b+1}$ equals its value at $S_{g,b}$ is omitted. The writer applies the patches of a group's beats to its left capture to build the capture at a checkpoint. Version 3 stores no patches; component kind `2`, which version 2 used for them, is retired and readers reject it.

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

1. Append the journals of the beats that have one to the group being built (§6.2).
2. A live writer writes the group as a `BEAT_GROUP` component at once. An export holds it until a checkpoint, or until it reaches one `BEAT_GROUP` page (§11.1), and then writes it.
3. When the GOP ends at a checkpoint, write the capture as a `STATE_ANCHOR` component after the group. A checkpoint is due at the first beat with a journal once the keyframe interval has passed (A10), at a resize, or once the journals since the last checkpoint take `CHECKPOINT_CAPTURES` (32) times the bytes of its capture (A13).
4. Write each held `GOP` record after the components it names; retain the capture in RAM as the next GOP’s `left_anchor`.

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

Beats $\text{beat\_count} \dots 15$ MUST have no slot in the `GOP` record.

---

## 10. Seeking, Reverse Traversal, and Playback Scheduling

### 10.1 Bidirectional Boundary Seek

Given a GOP with duration $D_{\text{gop}} = \text{gop.end\_ns} - \text{gop.start\_ns}$ and active `beat_count` $\in [1, 16]$ (§9.3), reconstructing boundary $b \in [0, \text{beat\_count}]$ ($S_{g,b}$):

The reader starts from the left checkpoint of the GOP and applies the journals of every beat with a journal since that checkpoint, following `previous_group` back through the earlier GOP records of the interval. When a later committed checkpoint is fewer beats away, it starts from that capture and undoes the journals in between, last transaction first. At the 16-second setting a boundary is at most 255 journaled beats from a checkpoint (A10).

During playback the reader keeps the screen it built. Inside a GOP it moves beat by beat. Moving into the GOP recorded directly after or before, it carries the screen across the boundary, because nothing is recorded between two neighboring GOPs. Only a jump to a GOP that is not a neighbor rebuilds the screen from a checkpoint. The reader changes the screen in place and lends it, and checks what the replayed transactions touched when the seek lands (A16).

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

## 11. Compression Architecture (Zstandard Pages)

### 11.1 Page Framing

Every component’s uncompressed payload is split into consecutive pages of `1..=65,536` uncompressed bytes, or `1..=4,194,304` bytes for a `BEAT_GROUP` component (`SIDECAR_SLAB` and `THEME` components MUST have `page_count == 1`). Why a group's pages are larger: a reader decodes a group whole, and the journals of many seconds compressed as one frame take a fraction of the bytes they take apart (A12). Each page is encoded independently:

- `codec = 0` (`STORED`): uncompressed bytes verbatim.
- `codec = 1` (`ZSTD`): single RFC 8878 Zstandard frame decoding to `uncompressed_length` bytes. If compressed frame length $\ge$ `uncompressed_length`, the encoder MUST write `codec = 0` (`STORED`).

### 11.2 Independent Pages

Every page decodes on its own: no component is compressed against another. A `COMPONENT` record's `flags`, `left_anchor_offset`, and `right_anchor_offset` MUST be `0`, and readers MUST reject a component with any of them nonzero. (Version 1 compressed some beat components against the two anchors of their second. Version 3 readers do not read version 1, and compressing a group against its left capture made it larger, not smaller: see A12.)

Decoders MUST configure `ZSTD_d_windowLogMax = 23` (`8 MiB`), rejecting any frame that requests more. Encoders SHOULD set `ZSTD_c_contentSizeFlag = 1` and `ZSTD_c_checksumFlag = 0` (the outer `PAGE` CRC-32C already verifies both compressed and uncompressed bytes).

---

## 12. Container Format (`THST0001`)

### 12.1 File Header (32 Bytes at Offset `0`)

| Offset | Field | Type / Value | Size |
|---:|---|---|---:|
| 0 | Magic | ASCII `"THST0001"` | 8 |
| 8 | Version | `u16 = 5` (A52) | 2 |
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
  `page_index:u32`, `codec:u16` (`0`=`STORED`, `1`=`ZSTD`), `reserved:u16=0`, `uncompressed_length:u32` (`1..=65536`, or `1..=4194304` in a `BEAT_GROUP`), `uncompressed_crc32c:u32`, `data:u8[payload_length - 16]`.
- **`2 = COMPONENT` ($32 + 8 \times \text{page\_count}$ B):**
  `component_kind:u16` (`1`, `3..=6`; `2` is retired), `flags:u16=0`, `uncompressed_length:u64`, `left_anchor_offset:u64=0`, `right_anchor_offset:u64=0` (§11.2), `page_count:u32`, `page_offsets:u64[page_count]`.
- **`3 = RUN` ($34 + \text{model\_len}$ B):**
  `run_id:u64`, `start_ns:u64`, `end_ns:u64`, `transport:u8`, `exit_kind:u8`, `exit_value:i32`, `terminal_model:blob`.
- **`4 = SPAN` (41 B):**
  `span_id:u64`, `run_id:u64`, `start_ns:u64`, `end_ns:u64`, `representation:u8`, `initial_state_offset:u64`.
- **`5 = GOP` ($72 + 5 \times \text{slots}$ B):**
  `span_id:u64`, `gop_index:u64`, `start_ns:u64`, `end_ns:u64`, `left_anchor_offset:u64`, `right_anchor_offset:u64` (`0` unless the GOP ends at a checkpoint), `previous_group:u64` (the previous `GOP` record since the left checkpoint, or `0` when this one follows it directly), `group_offset:u64` (the `BEAT_GROUP` component), `group_at:u64` (where this record's journals begin in the group's bytes), followed by one slot for each beat that has a journal, in increasing beat order: `(beat:u8, event_count:u32)`. `event_count` is nonzero in every slot.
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
4. **Strict map sorting:** `STATE_ANCHOR` and `ROW_SHIFT` entry lists MUST have strictly increasing `Key`s.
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
3. **Zstandard bindings (`zstd-safe`):** Reuse thread-local or handle-owned `CCtx` and `DCtx` instances, setting `DParameter::WindowLogMax(23)`.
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
3. **Phase 3:** `THST0001` / `THR1` container I/O, `CRC-32C`, Zstandard page codec, copy-on-write B-trees, and `THEND001` crash recovery.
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

Amended, 2026-12-04, by A14: the host records on its own clock, at most
twice a beat, and a read no longer makes a transaction. A quiet gap is still
not waited for.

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
- As first built, one transaction for every read from the terminal (A3).
  A14 replaces it: the adapter records at most twice a beat, on its own
  clock. The adapter keeps one state, sets the cells that changed since it
  last recorded, and libth records the difference from the writer's own
  screen.
- **(filled in)** `th_diff_states` takes a null `before`, meaning the
  writer's own screen. Why: with two states the host copies the whole screen
  for every recording.
- As first built, after 100,000 changed cells in one second, the rest of
  that second was recorded once a beat and not once a read, for the memory
  of A2. A14 removes the budget: at most 32 transactions a second bound it.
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
  within one read is recorded whole. Damage merging is not used: at each
  sample (A14) the adapter compares the screen with the one it last
  recorded.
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
accepts keyframe intervals of 1, 2, 4, 8, or 16 seconds. The default is 16
(A12).

- The first beat with a journal after the interval elapses ends a group
  with a keyframe, or an earlier beat by the size rule of A13. A resize ends
  a group with a keyframe on its recorded beat.
  Each keyframe resets the interval. Resizing keeps the span's beat clock.
- The writer seals and commits groups on the existing second schedule.
  Groups may end within a second at a keyframe. A second without changes
  or effects has no group. Within a group, beats without a journal have
  no slot. A journal can preserve effects or changes whose net patch is
  empty. The terminal renders the cursor's blink phase from cursor metadata.
- The group payload is laid out in §12.3. A zero right anchor offset means
  the group ends without a keyframe. `previous_group` points to the
  preceding group since the left keyframe, or is zero.
- A seek uses the spatial index to find the group at or before the time.
  It can replay journals from the preceding keyframe or undo them from a
  nearby committed keyframe. A seek into an idle gap holds the last state.
  At the 16-second setting, the preceding keyframe is at most 255 journaled
  beats away from a beat boundary that needs reconstruction.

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

### A12. Version 3: smaller recordings

Built, 2026-12-03. The file header's version is 3 (§12.1). Readers reject
versions 1 and 2 as unsupported.

Why: a 3,825-second session at 50 by 195 exported to 45,035,840 bytes of
HTML. The same session, re-recorded with these changes, exports to
2,189,483 bytes. The re-recording left out its 7 KB of logical text.

- An anchor stores its cells in three planes, not as map entries (§5.2).
  Measured on the session's 763 anchors (zstd level 3, 64 KiB pages):
  25,527,008 bytes as map entries, 33,456 a capture; 3,062,809 bytes in
  planes, 4,014 a capture. The pages were not the cause: the map entries of
  an empty screen compressed as one frame were about as large as in fifteen
  pages. Each cell's own 14 bytes of key and length were.
- Beat patches are not stored (§6.4). The journals reach every beat
  boundary from a checkpoint (§4.2), and the patches repeated them: on the
  session, patches took 3,065,553 bytes beside 3,915,820 for the journals.
- The journals of a GOP are one `BEAT_GROUP` component (§6.2), not one
  component a beat. An export groups the journals between two checkpoints,
  at zstd level 19, in pages of up to 4 MiB (§11.1). Measured on the
  session's journals: 3,915,820 bytes one beat at a time; 1,163,899 bytes
  grouped between checkpoints 16 seconds apart. Compressing each group
  against its left capture, as version 1 compressed beats, gave 1,383,477
  bytes, so groups are compressed on their own (§11.2).
- An export places its own checkpoints, at the end of the first portion
  with changes once 15 seconds have passed since the last one, and at a
  resize, whatever the source's spacing. The live default interval is 16
  seconds (A10).
- Playback carries the screen into the neighboring GOP instead of
  rebuilding it from a checkpoint (§10.1), so the interval costs only
  jumps. Measured with the browser decoder in Node on the exported session:
  a jump takes 19 ms on average and 44 ms at worst; a frame of continuous
  playback takes 2 ms on average and 24 ms at worst.
- `tests/size.rs` holds a size budget for a live recording and an export
  of streaming text, so a change that brings the old sizes back fails.

### A13. Checkpoints by size

Built, 2026-12-04. Amends A10, A12 and §9.1. The archive format does not
change: a reader finds checkpoints wherever the writer placed them.

A checkpoint is also due once the journals written since the last one take
`CHECKPOINT_CAPTURES` (32) times the bytes of that checkpoint's capture,
uncompressed, whatever the keyframe interval. A live writer and an export
both apply it (`writer_gop.rs`, `clip.rs`).

Why: a seek replays the journals from the checkpoint before it. A screen
that changes constantly writes journals many times the size of a capture
in a few seconds, and a jump then replays all of them. Measured with the
browser decoder in Node, 200 jumps into each export: on a 12.6-second
recording of a stress test (full-screen truecolor, combining marks and
emoji), the worst jump took 1,950 ms without the rule and 126 ms with it.
The 64-minute session of A12 exported to 1,553,605 bytes without the rule
and to 1,691,784 bytes with it, 9% more.

- The factor is measured. At 16, 32 and 64 the stress test's worst jump
  took 73, 126 and 174 ms, and the session's export grew by 18%, 9% and 2%.
  At 16 the export in `tests/size.rs` grew past its budget, to 67,111
  bytes against 62,000; at 32 it stays within it.
- The rule bounds a jump's replay to about 32 captures of journals, and adds
  at most about 1/32 of the uncompressed journals in captures.
- A12's measurements were made before this rule.

### A14. The recorder keeps its own time (backmux)

Decided, 2026-12-04. Amends §2, §6.3, A3, A8 and A9.

The host records the screen on its own clock, at most once per sample
interval: half a beat (`31.25 ms`, 32 a second) by default, or one beat
(`62.5 ms`, 16 a second) with `backmux config set recording-rate 16`.
Output marks the interval it arrives in. Once that interval has passed,
the host records the screen as it is then, as one transaction. A
synchronized update is recorded once it ends, or after 1 second. A resize
is recorded when it happens.

Why: the per-read rule of §6.3 recorded each write of the program, and a
program can write thousands of times a second. Measured on astroterm at
195 by 52 columns and rows (`--speed 50000 --fps 64`): recording each read
took 111% of one core, so the broker read the program's output slower than
the program wrote it, and the program ran slowed. Recording at most 32
times a second, the broker took 21% of one core, the program ran at its
own speed, and the recording grew by 235 KB a second. At 16 times a
second: 16% of one core and 126 KB a second.

- What is given up: the order of changes within one interval, and a screen
  shown for less than one interval.
- A second holds at most 32 sampled transactions, besides resizes, so the
  100,000-cell budget of A8 is removed.
- Moves of one region's rows in one direction within one interval are
  recorded as one `ROW_SHIFT` of their sum. Other repeated moves leave the
  difference of the two screens, in which motion search can find a scroll
  (A15).
- `th_state_set_cell` and `th_state_set_row_meta` keep blanks on spatial
  rows in their normal form (§5.7), as the writer records them. Before,
  each comparison found every blank the host had set different from the
  writer's, and the filter then dropped them.

### A15. Version 4: changes in planes, and motion search

Built, 2026-12-04. The file header's version is 4 (§12.1). Readers reject
versions 1 to 3 as unsupported. Amends §5.1, §6.1, §6.2, §6.3 and A14.

A journal stores each transaction's changes in planes: their operations,
then their keys, their lengths, the fields of their scrolls, and their
values (§6.2). A key's index is stored as its distance from the key before
it, and lengths as `varint`s.

Why: the same field of neighbouring changes is alike, and compresses far
better beside its own kind. In version 3 each change was stored whole, one
after another. Measured on version 3 journals before the change: keys took
about 21% of the bytes, the framing of each change about 11%, and XOR
deltas 61% to 69%. Each recording below was re-recorded in both versions
from the same transactions; sizes are exports, in bytes.

| Recording | Version 3 | Version 4 | Change |
| --- | ---: | ---: | ---: |
| The 64-minute session of A12 | 1,691,920 | 925,038 | -45% |
| nyancat, 77 seconds | 162,014 | 110,642 | -32% |
| The stress test of A13 | 6,478,452 | 4,447,466 | -31% |
| astroterm, 13 seconds (A14) | 1,992,232 | 1,204,732 | -40% |

- Jumps are faster. With the browser decoder in Node, 200 jumps into each
  export: the session's mean and worst took 20.1 and 43.8 ms (24.7 and
  51.5 ms in version 3), and the stress test's worst 106.8 ms (126 ms).
  The journals are smaller uncompressed, so checkpoints by size (A13) come
  further apart, but there is less to decode between them.
- `tests/size.rs` measured 113,365 and 45,297 bytes, live and exported
  (115,832 and 48,983 in version 3), and its budgets were lowered.
- A `ROW_SHIFT` stores no keys (§6.1). Its rows are whole rows, so its
  head gives every key, and each of its entries took 14 bytes of key and
  length besides its value. Its values join the transaction's planes.
- Motion search (`motion.rs`). Many programs scroll by drawing every row
  again a few rows higher, not with the terminal's scroll, and compared in
  place that is the whole region changed. When at least two rows' worth of
  a buffer's metadata and cells differ, the writer's comparison
  (`th_diff_states`, `th_record_scroll`) hashes each row of both screens.
  Rows whose hash appears once on each screen, at different rows, vote for
  the distance they moved; blank and repeated rows do not vote. The rows
  beside the block that moved the same distance join it. The transaction
  begins with that `ROW_SHIFT` when the scroll, at two whole rows for each
  row of distance, with what still differs after it, takes fewer cells than
  the changes in place. A scroll the terminal performed is weighed in the
  same way. Measured by rebuilding each screen of the recordings above and
  comparing them without the terminal's scrolls: the session's export went
  from 925,038 to 793,759 bytes (-14%, 209 scrolls found), and the stress
  test's from 4,447,466 to 3,228,329 (-27%, 63 scrolls); nyancat and
  astroterm do not scroll and did not change. The search took about 57 us
  a transaction more on the session.
- `th::change::diff` stays the comparison in place: it is the beat patch
  (§6.4), which holds no scrolls.
- **Not adopted:** storing each byte position of the cells' deltas as its
  own plane. On the same journals, compressed alone, it made the stress
  test's 70% smaller where planes made it 37% smaller, but astroterm's only
  19% smaller where planes made it 40% smaller.

### A16. Playback changes one screen in place

Built, 2026-12-04. Amends §10.1. The archive format does not change.

A reader keeps one working screen. Playing on from one moment to the next
applies the changes between them to that screen in place, and the reader
lends it until its next call (`Reader::playback_frame`, `th_get_state`)
with whether it changed since the last frame. `seek_time`, `seek_tier` and
`playback_viewport` still return a copy.

What the replayed transactions touched is checked once, when the seek
lands (`checked.rs`): each changed row's metadata and cells well formed and
all present, the links its cells name present, and its wide cells in pairs;
each other changed key well formed. Rows touched before a scroll are
checked where the scroll moved them. A seek whose transactions add or
remove a key, or change the screen's size, checks the screen whole, as
every seek did before.

Why: a frame cost a whole-screen check, a copy of the screen, a comparison
with the last frame, and the encoding of every cell for the page. Measured
natively on a 195 by 52 screen (nyancat), the check took 1.8 ms and the
copy 0.3 ms of a 2.6 ms seek. With the browser decoder in Node, playing at
32 frames a second, on the exports of A15 with motion search:

| Recording | Per frame before | Per frame after |
| --- | ---: | ---: |
| The 64-minute session | 3.66 ms | 0.81 ms |
| The stress test | 10.68 ms | 5.91 ms |
| astroterm | 10.01 ms | 6.42 ms |
| nyancat | 9.19 ms | 3.25 ms |

- A jump replays many transactions. Checking after each one made the
  worst of 200 jumps into nyancat take 308 ms; checking once when the seek
  lands, 41.8 ms (44.5 ms before the change, with one whole check).
- `changed` can be true for a frame that ends as the last one did, when
  changes and their undoing cancel out; it is never false for a frame
  that differs.
- `th_state` is laid out as a `State` so the C interface can lend the
  working screen without copying it.

### A17. Recording format 5: terminal moves between keyframes (`src/rec`)

Format 5 is a second recording format, in `src/rec`. It does not replace
the version 4 archive in this amendment: both are built. `th.h` still
reads and writes version 4 only; `th_rec.h` is the C interface for
format 5.

Reason. Version 4 compares whole screens on a clock and stores each
change with the value it replaced, in a 33-byte cell. Format 5 records
what the terminal did, in the order it did it, and stores no replaced
values. The owner's design asked for that order, for small data before
compression, and for no cost while a terminal is idle.

Time.

- A beat is 62.5 ms. A slice is 240 beats (15 seconds). A chunk is 16
  slices (4 minutes). Chunks sit on a 4-minute grid from the recording's
  first moment.
- A slice starts with a keyframe. The moves of its beats follow.
- While nothing changes, the recorder writes nothing: no beat, no slice,
  no chunk.

Moves. Between keyframes the record is a stream of bytes.

- Bytes 0 to 223 write one character of the current page of the code
  page at the cursor, with the settings in force, and move the cursor on.
- Bytes 224 and above are the other moves: the next beat, a cursor move,
  a setting (foreground, background, attributes, underline color, link),
  a scroll of a row range, a repeat, a page change, a new character of
  the code page, a resize, the cursor's look, the bell, the other screen,
  the end of the slice, and the start or end of one change (A20).
  `src/rec/moves.rs` lists each with its arguments.
- A setting holds until a move changes it, as in a terminal's own stream.
- A write that leaves the cell as it was is not recorded. The cursor
  still goes where the next recorded write happens.
- The moves of one beat stay in the order the host reported them.

Screen state. A cell is six numbers, one in each layer: character,
foreground, background, attributes, underline color, link. The character
is a number in the chunk's code page; the code page maps the number to
UTF-8 text. A keyframe writes each layer as runs of equal values.

Keyframes. A keyframe is full, or it is the difference from the most
recent full keyframe before it.

- A two-byte map in the chunk's lead-in has one bit for each slice: set
  when that slice's keyframe is full.
- The full keyframe may be in an earlier chunk. The lead-in then names
  that chunk and slice. A chunk whose map is zero holds no full keyframe.
- The recorder writes a full keyframe when there is none to refer to,
  when the screen's size differs, or when the difference is at least
  half the size of a full keyframe.
- A finished file ends with a list of its chunks and their maps, so a
  reader knows which chunks hold a full keyframe without reading them.

Compression. A chunk is compressed once, as one Zstandard frame, after it
closes.

- The open chunk goes to `NAME.tail` uncompressed as changes happen.
- A closed chunk goes to `NAME.closing` uncompressed and to a compressor
  thread. The recording thread does not wait for the compressor, except
  when a second chunk closes before the first is compressed.
- `rec::save::recover` puts the chunks that a crash left beside the file
  into the file.

Playback. A reader keeps no stored record of what a move replaced. It
notes that as it plays, and steps backward from its notes. A seek costs
one full keyframe, at most one difference, and the moves of at most 15
seconds.

The page. `rec::html` writes a recording as one HTML file. `web/reader.js`
is the same reader for a browser, and `web/check.js` checks it against
the Rust reader. While the page plays, it spreads the moves of a beat
across the beat's 62.5 ms.

Measurements, on synthetic sessions and one recorded session. They do not
cover a comparison with version 4 on the same session.

| What | Result |
| --- | ---: |
| 8 hours, a 195 by 50 screen of text, a clock that ticks each minute: 120 chunks at level 19 | under 40 KB in all; 2 full keyframes |
| A terminal that only moves its cursor for 2 minutes after one line of text | under 200 bytes |
| `examples/threc`, 8.3 s of two `terminaltexteffects` animations at 100 by 30 | 34 KB recording; 95 KB page, of which 49 KB is the player |

The C interface. `include/th_rec.h` (`src/ffi_rec.rs`) records into a
file, recovers after a crash, plays, and exports the page.
`tests/ffi_rec.c` calls it from C.

Not built for format 5: search and export to text. Format 5 holds
screens only: lines of text stay in the version 4 archive, and the page
plays them from there (A18).

### A18. The page plays lines of text (`src/rec/page_lines.rs`, `web/lines.js`)

Reason. §1.1: a span holds lines of text or screens, one at a time. A host
records format 5 only during a screen (`SPATIAL`) span: while a program
writes lines of text, the version 4 archive holds the lines and format 5
holds nothing. A page that played only format 5 had nothing to show then.
Recording screens during lines of text as well, to fill the page, cost
5.7 to 6 times the capture CPU of version 4 on line output (a build log,
100,000 lines), for screens that a reader of lines does not use.

What the page holds. `Recording::export_html_with_lines`, or
`th_play_export_html` with an archive, adds one block to the page: the
archive's spans that touch the range, with their kind, and its lines, as
edits in the order they happened (the format is in `page_lines.rs`). The
block is compressed as one Zstandard frame, at the export's level or 19.
It holds the 43 lines begun last before the range, so the range's first
moment fills the tallest terminal size, and every line version in the
range.

Layout. `web/lines.js` lays the lines out as `layout_viewport` with anchor
0 does (§8): the newest line's last row at the bottom. The terminal size
is the viewer's choice in the page: 80 by 25 at first, 100 by 30, 120 by
30, or 132 by 43. The choice applies to lines only; it is greyed out while
a screen shows. `tests/page_lines.rs` lays out every beat of an archive at
each size with both and compares the screens, cell by cell, with the
cursor.

Every version. A9 makes two versions of a line at one moment one, the
second: a reader that asks for a line as of a moment gets only the
second. The page plays every version in order, so a version that a
change at the same moment would replace can be kept: after
`Writer::keep_line` (`th_keep_line`), the line's next change makes a new
version. A host calls it before a change that overwrites what the newest
version shows, such as a spinner's next step in the same read. Changes
that only add glyphs still fold into one version.

Timing. The page spreads a beat's line edits across the beat, as it
spreads moves (A19). In a beat that a switch between lines and screens divides,
each side spreads its own changes across its own part of the beat, so no
change passes while the other side shows. `th_rec_before_beat` gives the
last moment of the beat before a time: a host records a screen span's
opening screen then, so that it is in place as the span's beat starts.

Measurements. Backmux's `scripts/recorder_battery.py`, 120 by 40, each
workload once, against Backmux with version 4 alone:

| Workload | Size | Capture CPU |
| --- | ---: | ---: |
| A build log | 1.00 | 1.01 |
| 100,000 lines as fast as the terminal takes them | 1.00 | 0.99 |
| A person typing at a shell | 1.00 | 0.91 |
| A pager (a screen) | 0.12 | 0.03 |

An 11.4 s session of 100 by 30, with 82 lines of a build log and a 3 s
full-screen part: a 67 KB page, of which the lines are 2.0 KB and the
screens 1.5 KB.

### A19. Players play on the beat schedule (`src/played.rs`, `src/rec/play.rs`)

Reason. Format 5 holds every change of a screen in the order the program
made it, and the page shows a beat's moves one after another across the
beat (A17). The page showed a beat's line edits the same way (A18), but
counted their beats from the page's first moment, not from the start of
their run. The other players showed no part of a beat: a reader that asks
for the lines as of a moment gets one version for all of that moment's
versions (A9), and `Recording::seek` gave a beat's last screen. A spinner's
eight steps written in one read played as the last step.

The beat schedule. A beat is 1/16 s. A run's beats count from the start of
the run. A host starts a run and its format 5 part at the same moment
(Backmux's `record.c` does), so a run's line versions and its moves fall
in the same beats. Before the first run, beats count from 0.
`Reader::beat_start` gives the start of a moment's beat.

Lines. The text timeline holds every line version in the order it was
written, by time and ordinal (§13.3). A `Cut` is a place in that order.
`layout_by` lays the lines out as of a cut, as `layout_viewport` lays them
out as of a moment: a version written at the cut's time after the cut is
not shown, and a line that such a version begins has not begun.
`played_cut` gives the cut a playing player shows at a time: every version
of the beats before, and the first part of the beat's own, as large a part
of them as the time is of the beat, rounded down. A paused player shows
the whole beat: every version up to the beat's last moment.
`layout_played` lays out a player's cut, with anchor 0.

Screens. `Chunk::seek_part` plays the moves of the beats before and the
first part of the beat's own moves, rounded down, as `web/reader.js` `to`
does: each byte code except a beat or the end of a slice is one move, and
the moves of one change count as one (A20).
`Recording::seek_spread` gives the part that a time has reached.

Divided beats. Where the start or end of a span divides a beat, the side
the playhead is in shows all of the beat's changes across its own part of
the beat. `Reader::beat_time` gives the time to show: as far through the
beat as the playhead is through its side's part. A span still open divides
no beat. `web/lines.js` `place` does the same in a page.

C interface. `th_reader_beat_time` and `th_layout_played` (`th.h`), and a
`spread` argument to `th_play_seek` (`th_rec.h`): true while a player
plays, false while it is paused. The page's lines block holds each run's
start (`page_lines.rs`), and `web/lines.js` counts the lines' beats from
it.

Tests. `tests/played.rs`: a beat's start, a beat's versions in order, two
lines begun at one moment, and a divided beat. `tests/page_lines.rs`
compares the page with `layout_played` partway through each beat of two
runs, the second off the first's beats. `tests/rec5.rs` compares
`Recording::seek_spread` with `web/reader.js` partway through beats of two
parts.

Measurements. A frame of 80 by 25 at 2,000 moments of an archive in memory
that holds 100,000 lines written in 10 s, 625 in each beat:
`layout_viewport` 1.56 ms, `beat_time` with `layout_played` 1.60 ms. The
archive format does not change.

### A20. One change: moves a player shows at once (`src/rec/recorder.rs`, `src/rec/play.rs`)

Reason. A player shows a beat's moves one after another across the beat
(A19). Some changes are a whole new screen: the screen after a
synchronized update, or after a program clears the screen and draws it
again. A host gathers such a change and reports the cells that differ,
row by row. Played one after another, those cells showed rows of two
pictures at once: in Backmux's demo, a block that moves down the screen
was torn at 70% of the moments of its part while the page played.

Format. Byte code 244 begins one change, and the next 244 ends it. The
moves between are one move for a player: `moves_in_beat` and
`web/reader.js` `count` count them once, and `Player::run` and
`web/reader.js` `to` never stop between them. A beat or the end of a
slice ends a change. The format's version does not change: a file without
244 reads as before.

Recorder. `Recorder::begin_change` and `end_change`. The change begins in
the stream with its first move, so a change that moves nothing writes
nothing. A change still going on as its beat ends goes on as one change of
the next beat.

C interface. `th_rec_change_begin` and `th_rec_change_end` (`th_rec.h`).
Backmux reports each whole screen it records (`record_moves_sync`) as one
change.

Tests. `tests/rec5_change.rs`: a change between two moves is shown at once
at every part of its beat, in order with them; a change that goes on into
the next beat; a change that moves nothing writes nothing; and the page's
reader shows what the Rust reader shows at 200 moments of each beat.

### A21. Spool mode: a recording made on one machine and kept on another (`src/rec/save.rs`, `src/rec/receive.rs`)

Reason. Backmux runs a program on another machine through a small
program it copies there, and keeps the program's recording on the machine
that started it. The other machine may be small, and the connection
between the two may drop for minutes. So the other machine compresses
nothing and keeps every chunk until this machine has it.

Spool mode. `FileRecorder::spool` (`th_rec_create_spool`) records as
`create` does, with three differences.

- `NAME` gets the 16-byte file header and nothing more.
- Each chunk that closes goes to `NAME.chunk-<start time>`, where the start
  time is 16 lowercase hex digits. The chunk is uncompressed, and the file
  is whole once it has that name: it is written as `NAME.chunk-<start
  time>.part`, forced to disk, then renamed. The host deletes the file once
  the other machine has it.
- `finish` writes the last chunk the same way, then `NAME.end`: the end
  time, 8 bytes, little endian.

The open chunk goes to `NAME.tail` as always.

Receiving. `receive::Receiver` (`th_rec_rx_*`) puts the recording
together. The host first copies the spool's `NAME`, which is the header.
The host keeps `NAME.tail` a copy of the spool's tail, so a reader plays
the recording while it is made. `Receiver::chunk` takes the bytes of one
chunk file and compresses them into `NAME`. It removes `NAME.tail` when
the tail held that chunk. A chunk that the file already holds changes
nothing, so a host may send a chunk again after a connection drops before
the chunk is acknowledged. `Receiver::finish` ends the file with the list
of its chunks at the spool's end time.

Order. The host sends each closed chunk before the tail that follows it.
A tail may lean on the chunk before it for its keyframe (A17), and a
reader cannot use that tail until the chunk is in the file.

Crash. `Receiver::chunk` writes the chunk to `NAME.closing` before it
puts the chunk in the file. A reader sees that chunk beside the file. The
next `Receiver::open`, or `save::recover`, puts it in.

Sizes. A chunk in a spool is the uncompressed record, so it is larger
than the chunk in the finished file. It stays on the other machine only
until this machine has it. The format does not change: the finished file
is the file that `FileRecorder` makes.

Tests. `tests/rec5_spool.rs`: a 25-minute recording made in spool mode,
put together while it is made, played while it grows, with every chunk
sent twice after 12 minutes and the receiver opened again at 17 minutes,
gives the screen of every recorded beat. A chunk left in `NAME.closing`
goes in with `Receiver::open` or `save::recover`.

### A22. A call log: an archive's calls made on another machine (`src/calls.rs`, `src/ffi_calls.rs`)

Reason. Backmux keeps the recording of a program that it runs on another
machine on the machine that started it (A21). The recorder runs beside
the program, so the archive's times are the program's times. The archive
cannot be written there and copied byte for byte. A program that is
started again records its next run into the same archive, and the writer
reads back the pages it wrote earlier (§14). So the other machine would
need the whole archive before each run.

The call log. `calls::CallLog` (`th_writer_open_calls`) takes the calls
that a recorder makes to a writer and writes each call as one frame. A
frame is its length (u32, little endian, without the length itself), the
call (one byte), and the call's fields. Times are u64; ids are varints. A
screen at the start of a spatial span is the state's anchor encoding
(§12.4). The log gives back ids of its own, starting at 1, for runs,
spans, lines, themes and hyperlinks. The log writes nothing else and reads
nothing. A call that reads the writer's archive or screen is not taken:
`th_diff_states`, `th_record_scroll`, `th_set_keyframe_seconds`,
`th_sync` and `th_flush` give `TH_ERR_UNSUPPORTED`.

Glyphs. Each glyph of an edit is a varint of its text's length, its width
and whether a style follows (`length << 3 | width << 1 | style`), then its
text, then its style when the style differs from the glyph before. A line
of plain text costs two bytes a glyph: 1,000 glyphs log in under 2,100
bytes, with the frame.

Replay. `calls::Replay` (`th_calls_*`) makes the calls of each whole frame
on a writer, in order, with the times the frame holds. It maps each id the
log gave to the id the writer gave, and a hyperlink id in a glyph's style
the same way. A frame cut short waits for the rest of its bytes. A frame
that names an id the log never gave, or a call that does not exist, is
`Corrupt`. The writer may be an archive with earlier runs: the replay goes
on after them.

What the archive is. A replay on a writer makes the archive that the same
calls make on that writer directly, byte for byte. The tests check this
for a new archive and for an archive with an earlier run.

Tests. `tests/calls.rs`: the replayed archive equals the direct one, for a
new archive and for one with an earlier run, with the log given in pieces
cut at any byte; a damaged log is refused. `tests/ffi_calls.rs`: the same
through the C interface, from a log written through an `io` that has only
append and flush.

### A23. A recording read through calls (`src/rec/file.rs`, `src/ffi_rec.rs`)

Reason. Backmux plays the recording of a process on another machine
without copying the recording first. It reads only the bytes that the
player shows, and keeps the bytes that cannot change.

The calls. `th_play_open_io` opens a recording through two calls in place
of its files: `size` gives a file's size, or says the file is not there,
and `read_at` gives a range of a file's bytes. File 0 is the recording, 1
its `.closing`, and 2 its `.tail`. The recording is read a range at a
time, as a file is. `.closing` and `.tail` are read whole when the
recording opens, as `th_play_open` reads them, and `th_play_refresh` reads
them again through the same calls. A failed `size` or `read_at` of the
recording is `TH_ERR_IO`; a `.closing` or `.tail` that cannot be read is
left out, as a missing file is.

What a reader may keep. `th_play_kept_end` is where the last whole chunk
of the file ends. The bytes before it never change: chunks are only
appended, and an append or a recovery cuts the file back to that point
before it writes. The list that a clean finish writes after the chunks,
and a chunk cut short by a crash, can change. `.closing` and `.tail` change
while the recording runs.

Tests. `tests/ffi_rec.c`: a recording still being made, played through
calls that read its files, shows what a refresh adds; the end that may be
kept is the header while no chunk has closed, and after a clean finish it
is the end of the chunk, before the list.

### A24. HTML export CRT option and web player font sizes (`src/rec/html.rs`, `src/ffi_rec.rs`, `web/`)

Reason. Callers exporting an HTML page need to choose whether the page opens
with the CRT (cathode-ray tube) view turned on. Viewers playing line
recordings on large screens also need larger font sizes and a Fit choice that
scales the recording's own width to the player.

HTML export. `Export` gains `crt: bool` and `cols: Option<u16>`. When `crt`
is true, `export_html` and `export_html_with_lines` write the CRT checkbox
with `checked`, so `web/player.js` turns on the CRT view at load when WebGL
is available and leaves the plain view otherwise. `export_html` and
`export_html_with_lines` also emit `"widths":[[seconds,cols],...]` in
`data-th-head` from the exported chunks' keyframes and resize moves
projected onto `[from, to]`, falling back to `cols` when no screen chunks
exist. `th_play_export_html` and `th_play_export_html_fd` (`th_rec.h`) take
`bool crt` and `uint16_t cols` (0 for none).

Font sizes. The web player's font-size menu (`web/player.html`) adds `32`,
`36`, `40`, `48`, `56`, `64`, `72`, and `96` plus `Fit`, keeping `14`
selected by default. Fixed sizes stay fixed regardless of viewport width.
`Fit` chooses the largest font size between 8 px and 96 px at which the
terminal width in effect at the current playback time fills the player's
width, and recomputes on viewport resize or terminal width change.
`Recording.width(seconds)` caches each chunk's keyframe and resize widths
without seeking; when neither `data-th-head` `widths` nor screen chunks give
a width, `Fit` falls back to the widest line via `Lines.maxWidth`.

Tests. `tests/rec5.rs`: exported HTML has the CRT checkbox `checked` with
`crt: true` and unchecked with `crt: false`, carries the added font-size
options, and records width changes across resizes, post-resize clips, and
chunkless exports with or without `cols`. `tests/ffi_rec.c`: calls
`th_play_export_html` with both `false` and `true`.

### A25. HTML export options, configurable controls, font sizes to 128, exponential jog control, and terminal metadata (`src/rec/html.rs`, `src/ffi_html.rs`, `include/th_rec.h`, `web/`)

Reason. Embedded HTML recordings need configurable initial playback state
(speed, font size, autoplay, loop, and CRT view), independently hideable
controls that take zero layout space when omitted, font sizes up to 128 px
for high-DPI displays, continuous bidirectional exponential speed control,
and neutral terminal behavior metadata for the player.

C and Rust interfaces. `HtmlOptions` (`src/rec/html.rs`) and
`th_html_export_opts` (`include/th_rec.h`, `src/ffi_html.rs`) carry
`initial_speed` (`-1000.0..=1000.0`), `initial_font` (`0` for `Fit`, or
`8..=128`), `cols`, a `controls` bitmask (`TH_HTML_CTRL_PLAYBACK`,
`TH_HTML_CTRL_SCRUB`, `TH_HTML_CTRL_SPEED`, `TH_HTML_CTRL_JOG`,
`TH_HTML_CTRL_FONT_SIZE`, `TH_HTML_CTRL_TIME`, `TH_HTML_CTRL_CRT`, and
`TH_HTML_CTRL_ALL`), `crt`, `autoplay`, `loop`, `agent_harness`, and
`mouse_reporting`. `th_play_export_html_opts_fd` exports to an open file
descriptor using these options; `th_play_export_html` and
`th_play_export_html_fd` keep their signatures and use defaults.

Web player. `web/player.html` extends the font-size menu to `8..128` plus
`Fit`, and `web/player.js` raises the `Fit` cap from 96 px to 128 px and
inserts custom initial font sizes in sorted numeric order. Omitted controls
receive the `hidden` attribute (`display: none !important`), and `<nav>` is
hidden when all controls are omitted. `web/jog.js` adds a horizontal
bidirectional jog slider synchronized with the speed dropdown. The
center pauses. Each half covers 0.0001× to 100×. Each half uses a logarithmic
scale from 5% to 44% of the distance from center, holds 1× through 56%,
then rises logarithmically to 100×. The playback clock uses the unrounded rate.
`<section data-th-recording>` carries neutral
`data-agent-harness="yes|no"` and `data-mouse-reporting="on|off"` attributes.

Tests. `web/check_jog.js` checks exponential jog math and control sync.
`cargo test`, `cargo clippy --all-targets -- -D warnings`, and
`cargo build --lib --target wasm32-unknown-unknown` verify the crate.

### Status of the build (§19.2)

| Phase | What | State |
| --- | --- | --- |
| 1 | State, 33-byte cell, blank normal form, the three changes, the filter | Built; tests in `tests/` |
| 2 | Logical text, piece-trees, reflow | Built (`text.rs`, `lines.rs`, `layout.rs`); tests in `tests/lines.rs`; see A9. Backfill into a spatial span is not built |
| 3 | File header, record frame, CRC-32C, commit and crash recovery | Built (`record.rs`, `commit.rs`, `crc.rs`, `io.rs`); tests in `tests/container.rs` |
| 3 | Pages and components | Built (`component.rs`). See A12 and `tests/pages.rs`. |
| 3 | The copy-on-write B-tree the four indexes are made of | Built (`btree.rs`); tests in `tests/indexes.rs` |
| 4 | Beats and seconds in memory, patches (in memory only), A1 and A2 | Built (`beats.rs`, `sweep.rs`); tests in `tests/beats.rs` |
| 3, 4 | The writer and reader for spatial spans: runs, spans, seconds on disk, journal groups, seeking to a moment, export | Built (`writer.rs`, `writer_gop.rs`, `reader.rs`, `reader_playhead.rs`, `checked.rs`, `gop.rs`, `journal.rs`, `motion.rs`, `clip.rs`); see A15 and A16. Tests in `tests/archive.rs`, `tests/playback.rs`, `tests/motion.rs`, `tests/size.rs` |
| 4 | The spool for a second larger than its memory budget; the playback scheduler | Not built |
| 5 | The host adapter in backmux | Built for screens and lines (`src/console/record.c`, `record_text.c`); see A8, A9, A14. Resize backfill (Appendix A item 4) is not built. Tests in backmux's `tests/test_record.sh` |
| | The C interface (`th.h`) | Built for what exists above (`src/ffi.rs`, `src/ffi_lines.rs`, `include/th.h`); tests in `tests/ffi.rs`. The header lists what §17 names that is not in it |
| | Recording format 5 | Built in Rust (`src/rec`, `web/`, `examples/threc`); see A17, A20, A21 and A23. Tests in `tests/rec5.rs`, `tests/rec5_change.rs`, `tests/rec5_spool.rs` and `tests/ffi_rec.rs`. C interface in `th_rec.h` |

### A26. Format 6 screen history and playback

The spatial file retains the THREC005 envelope. New chunks carry THK6.
A52 requires THK6 chunks. This extension applies to
the move stream, independently of the THST archive version.

A beat lasts 62.5 ms. Move ordinals preserve stream order. For playback
within a beat, pen, page and glyph definitions take no time. Repeated
writes advance by cell count. OP_ONE encloses a single observable change,
including any scrolls within it. A slice normally spans 240 beats. After
256 KiB in one slice the next active beat starts another chunk, so the
limit does not split a change. A chunk may still refer to a full keyframe
in an earlier chunk.

* OP_BITMAP_GS (246) has a varint byte length followed by a mask of
  ceil(columns / 8) bytes per row, low bit first. A varint counts styles.
  Each style contains the five non-glyph layers as varints. In row order,
  each set bit has one glyph number in the glyph stream and one zero-based
  style number in the following style stream. The cursor and pen do not
  move. The writer compares this representation with sparse writes.
* OP_SCROLL_ROWS (247) has the operands of OP_SCROLL followed by an
  unsigned varint. Bit i indicates a soft wrap after displaced row i.
  The C entry point th_rec_scroll_rows accepts this mask. The original
  th_rec_scroll remains available.
* Codec 2 uses a raw Zstandard dictionary of the first 32 KiB of the
  first chunk's uncompressed payload, or the whole payload if shorter.
  The first chunk is independent. A writer selects codec 2 only when it
  saves space. Backmux uses level 12. Recording::record expands dependent
  records for standalone use, including HTML export.

The trailer includes the byte length of ScrollIndex as a little-endian
u32 followed by its bytes before the final trailer length. Each reference
identifies a beat, move, screen, region and displacement. With bit 31 set,
the lower 31 bits of the move identify an opcode byte offset from the
chunk body start. This addresses an eviction inside OP_ONE without
exposing an intermediate frame during playback. th_play_scrollback_at
selects a playback timestamp for count and view. Zero selects the tail.

Backmux reserves OP_EXTRA payloads beginning with NUL and BM6. A followed
by a little-endian u16 marks a foreground boundary and counts inherited
rows to skip. T precedes a flags byte and UTF-8 title. Bits 0, 1 and 2
indicate an agent harness, mouse reporting and application scope.
M precedes little-endian top and bottom u16 values and a signed i32
displacement when motion was detected but sparse writes cost less.
The previous extra value is restored in that change. Index entries with
zero displacement mark boundaries. Bottom 65535 identifies a foreground
boundary. Displaced cells are read from the frame before the move.

A Linux x86-64 capture of Gemini CLI help, Vim and a partial scrolling
region at 100 columns by 30 rows produced 270 references in a 20,615-byte
chunk before compression and 6,491 bytes at level 12. Forward replay and
individual seeks agreed on all 284 displaced rows. On that run the mean
seek and comparison took 51 microseconds per upward scroll. The dense
40 by 100 cell regression test checks a first change under 9,000 bytes
and an early chunk boundary within 40 beats.

### A27. Playback viewports

The playhead selects the same operation when playing, paused or seeking.
At the recording end, include the last beat in full. This supersedes the
paused display rule in A19. The whole-beat reader calls remain available.
Pausing within a beat used to reveal output and scrolls from later in
that beat.

After th_play_seek, th_play_fill_state composes the frame and its
viewports. th_play_wheel takes a zero-based row and column. Positive
deltas move toward older content. th_play_scrollbar reports the number
of displaced rows and the distance from the selected frame. When bit 1
of the BM6T flags is set, the application controls scrolling. Both
scrollbar values are zero and each region has its own position. Hit
testing chooses the smallest matching rectangle, then the most recently
created one on a tie. Otherwise the terminal scrolls as a unit. The agent
flag is independent. th_layout_playback and th_play_lines_wheel use a
logical line and glyph position for text.

An anchor names the displaced row by beat, operation and row within the
source frame. Equal text can occur at different positions. Replaying the
references up to the playhead reconstructs the rows available there.
Downward motion removes rows from that region's history. If the anchor
is unavailable, show the selected frame. A viewer can return to the
edge to resume following output. A second playhead reads the cells before
each displacement. The index contains no cell copies.

th_rec_region uses the existing Format 6 OP_EXTRA and ScrollIndex
encodings. The 20-byte payload starts with NUL and BM6R. The next byte
selects a move or definition (0), removal (1), discard of all history
(2) or discard of one region's history (3). Five little-endian u16
values give the identity, top, bottom, left and right. Bounds are
inclusive. A signed little-endian i32 gives the rows moved upward.
Identity zero matches by bounds. A nonzero identity can change bounds.
The host reports cell damage separately. The marker and restoration of
the previous extra are atomic.

A zero displacement with bottom 65534 points by opcode byte offset to a
region marker or OP_RESIZE. For a resize, top gives the previous last
row so a region that reached the bottom can follow the edge. A discard
of all history uses the existing boundary with bottom 65535 and top 0.
The archive header and move opcodes are unchanged.

On Linux x86-64, a 100-column, 30-row recording of 100 atomic redraws
of a 50-column, 28-row rectangle occupied 396 bytes without region
markers and 664 bytes with one marker per redraw at Zstandard level 12.
The release build took a mean of 1.10 ms to compose the region three
rows back over 1,000 calls to Regions::overlay on that recording.

### A28. Rows still on screen when scrolling starts

A scrolled viewport can include both evicted rows and rows still on
screen at the wheel event. An anchor on the first row alone lets later
output replace the lower rows when a partial region scrolls or redraws.
Keep the last available eviction and the selected frame position with
the anchor. Resolve the lower rows from that frame, including the cell
position inside a repeated write. This requires no new recording bytes.

The scrollbar continues to use the current history. Each region keeps
its own frame position. At an earlier playhead position, after a change
of bounds, or when the last eviction is unavailable, use the selected
frame for the lower rows. Returning to the edge releases the anchor.

### A29. Search results and exact playback positions

A search result identifies one recorded occurrence. Equal rows at different
positions remain distinct. A logical result carries its line, observation
time and version ordinal. A screen result carries its row, beat and move
ordinal or operation byte offset. The two largest unsigned 64-bit operation
values select a spread frame and a complete beat, respectively.

The C interface in `include/th_search.h` opens a private local archive
reader. A negative row selects a time range. A cell selects the region
under the pointer at the specified time. Regions use A27 and A28.
The worker signals a new page through a socket. An edit carries the caller's
generation number. The done flag reports exhaustion independently of
page size. A failed scan can have partial results.

A query is a case-sensitive substring. Each refinement tests the previous
refinement's candidates. Backspace restores the references removed at that
step. Exclusions apply after text matching. The profile keeps up to 64
distinct lowercase hashes of ASCII alphanumeric words of at least two
characters. The hash is 32-bit FNV-1a. Two nonempty profiles match when
twice the intersection size divided by the sum of their sizes reaches 0.45.

Enter reconstructs the exact cut. Subsequent playback uses the corresponding
fraction of the beat. This distinction matters because several events can
share a timestamp. HTML embeds the worker and archive decoders in the
player script. The page metadata includes the recording origin in milliseconds
for timestamp display. The archive and screen encodings are unchanged.

### A30. Search cache and Rust interface

On Unix, `search::Search` owns the reader, worker and notification socket.
The C functions in `th_search.h` use this worker. Read the current page
after the socket becomes readable. Match its generation to the edit.
`Hit::reconstruct` returns the state at the occurrence and a playback time.
Keep the occurrence for exact reconstruction when timestamps coincide.

Rust callers can also use `Search::watch`. Each reader supplies its
own sequence number to `Watch::wait`. A condition variable wakes readers
on publication or close. The worker keeps only the latest immutable page.
Readers can keep a previous page while handling a result.
Event loops can register an `Arc<Waker>` with `Watch::listen` before
checking the current page. Publication and close call each registered
waker outside the mailbox lock. A waker should schedule work promptly.
Drop the last strong reference to remove a listener.
A wake already in progress can still complete.
`Search::from_source` accepts an archive source and an optional text
filter. The worker applies the filter before matching, profiling or caching
text. `Hit::reconstruct_from` uses the supplied source for playback.
Callers must apply their display policy to the reconstructed state.

Native and HTML searches store each occurrence under its longest matching
query prefix. After discovery, release the rejected candidates for the empty
prefix and the first two characters. Keep all current matches, including
those hidden by exclusion examples. When half or fewer of the scanned
occurrences match, also release prefixes retaining at least 85 percent.
A prefix with no rejected candidates needs no storage for its rows.

The page reports the shortest restorable prefix in Unicode characters,
the retained occurrence count and the traversal count. Edits below that
prefix start a new progressive traversal with the selection and examples.
Other refinements and reversals use the retained candidates. The archive,
screen and C representations are unchanged.

In a Linux release build, three runs over 50,000 generated logical lines
gave median first scan times of 1.30 seconds before and 281 ms after
the cache and index changes. At 400 matches for `error ma`, allocated
process memory fell from 9.09 to 2.10 MB, measured by glibc `mallinfo2`
using `uordblks + hblkhd`. Reversing from `err` to `er` took 274 ms
to recover 50,000 lines. The previous cache took 3.9 ms for that edit.

### A31. Search selection and exclusions

`Search::start` installs the initial query, selection and exclusion profiles
before discovery. A page identifies the excluded examples by occurrence.
It also distinguishes a fixed occurrence from following the first or last
match. A host can restore these settings without retaining result rows.

An explicit line or occurrence selection waits for traversal to finish.
A missing selection keeps the previous anchor. `Page::issue` and
`th_search_issue` distinguish an unavailable match, an empty word profile,
the eight-example limit and an empty undo list. Callers can explain a
rejected edit without treating the recording as unreadable.

### A32. Playback restricted to a run

A session can contain multiple runs. A caller showing one run needs a
boundary for historical backfill. The Rust method `Reader::layout_run_by`
stops at the first logical line from a different run. The ordinary
session viewport keeps its existing backfill across runs.

`Hit::reconstruct_in` checks the run and the logical version's recorded
ordinal. Spatial reconstruction and `Viewport::seek_in` reject a first
screen that would come from a chunk before the specified run.

`Reader::run_window` computes the committed interval for a run.
The final run includes any later screen data. Earlier runs stop before
the following launch. `Reader::position` and the C reader share the same
selection after commit recovery. Check the returned run and time after a
seek because recovery can select an earlier commit.

The C call `th_play_select_run` selects that interval for the playback
viewport, scrollback, search frames and HTML export. Run zero selects
the latest committed run. Selecting another run resets scroll positions.
A refresh of the same run preserves the scroll position. Call the
selector again after refreshing a growing recording to extend its end.

An HTML page for one run can carry earlier lines and complete chunks
from that run to reconstruct the first screen of a clip. A clip limits
playback. Do not use clip boundaries to redact part of a selected run.
Selecting a run excludes previous runs from the logical line table and
the list of screen chunks.

### A33. Relaunch within a beat

A clean finish records the actual end time. Appending uses that time
instead of rounding it up to the end of a 62.5 ms beat. The next chunk
must still start after the preceding chunk's start. Without an index,
recovery uses the end of the last recorded beat.

`FileRecorder::run_start_ns` and the C call `th_rec_run_start` report
the new clock origin. Use it for the corresponding run in the archive.
This keeps the logical and spatial timelines together after recovery.
A regression test records five runs within one beat and reads each one
back in reverse order. The archive and screen formats are unchanged.

### A34. Multi-region motion inference and dynamic region bounds

A screen redraw inside one change (`OP_ONE`) can scroll several independent
rectangles or panes without host `th_rec_region` calls. `MotionStage`
partitions row damage into horizontal column bands and searches vertical
displacements `k` in `-16..=16` on each band. Full-width displacements emit
`OP_SCROLL` when the move encoding saves bytes, or a 13-byte `\0BM6M`
marker in `OP_EXTRA` when in-place cell writes are shorter. Sub-width
rectangular displacements emit a 20-byte `\0BM6R` marker (`id = 0`,
`action = 0`) before the replacement cell writes. Sub-width candidate
scoring omits full-width vacated-row clear penalties because `\0BM6R`
does not clear cells outside the rectangle.

An application with a growing or shrinking bottom status area changes the
bottom row of its scrolling region without assigning a nonzero region id.
When `Regions::select` in Rust or `thHistory` in `web/history.js` receives
an upward move (`id = 0`, `action = 0`, `k > 0`) that matches no existing
bounds, it reuses a unique `id = 0` region sharing `(left, right, top)` if
the new bounds do not overlap another populated region. Downward-only
untracked moves (`id = 0`, `action = 0`, `k < 0`) with no matching region
do not allocate empty regions, preventing a contracting footer from
blocking subsequent growth of the main region.

Crash recovery (`FileRecorder::recover`) preserves `SEEDED` (Codec 2)
chunks by passing the first closed chunk's decompressed payload as the
Zstandard dictionary when sealing `.closing` or subsequent chunks.

In the seven-phase `v6_stress` conformance benchmark on an 80 by 24
screen (656 recorded frames across fixed footer, dynamic footer, fixed
header, sidebars, side-by-side split panes, stacked split panes and
bidirectional scroll reversal), Rust and JavaScript decoders match with
zero cell mismatches across all 656 frames and compress to 19,200 bytes.

### A35. Live Format 6 streaming transport and input backchannel

A recorder can stream an active Format 6 session over any reliable byte
transport (`rec::stream`). A connection optionally begins with the 8-byte
greeting `THSTRM06`, followed by framed packets. Each packet carries a
12-byte header: 2-byte magic `T6`, 1-byte tag, 1-byte flags (bit 0 selects
Zstandard payload compression), 4-byte little-endian payload length and
4-byte little-endian Castagnoli CRC-32C over the first 8 header bytes and
the payload.

Server tags carry session metadata (`0x01` `ServerHello`), late-joiner
state (`0x02` `Bootstrap`), incremental open-chunk bytes (`0x03`
`TailDelta`), closed Format 6 chunks (`0x04` `ChunkSealed`), interleaved
logical archive records (`0x05` `LogicalThst`), keepalive replies (`0x06`
`Pong`) and termination (`0x07` `End`). `Bootstrap` encodes the current
6-layer `Frame`, the active full keyframe, the open chunk's defined glyphs
and the `MoveWriter` pen state at `tail_offset`, allowing a late subscriber
to decode subsequent `TailDelta` packets without replaying prior moves.

Client tags carry subscription flags (`0x81` `ClientHello`), upstream
control (`0x82` `Input`) and keepalive probes (`0x83` `Ping`). `InputEvent`
encodes raw VT bytes, structured keyboard keys with Shift/Alt/Ctrl
modifiers, zero-based cell-coordinate mouse events (press, release, drag,
move and four-way wheel), bracketed-paste payloads and viewport resize
requests. `StreamClient` in Rust and `thStream` in `web/stream.js` share
the wire encoding.

When capturing a two-pane 100 by 26 `backmux` compositor scrolling 60
lines while an outer `ripple` effect animates, pre-effect GUI capture
writes 2,031 compressed bytes (39 `\0BM6R` regional scrolls, 0 bytes per
second while panes are idle). Post-effect compositor capture writes
157,594 compressed bytes in 0.8 seconds (77.6 times larger), so post-effect
capture remains session-transient and is never persisted to configuration.

### A36. Era display presets, optional log filter and standalone binaries

`CrtProfile` and `web/crt_profiles.js` define twelve presets (`modern`,
`classic`, `ibm-3278`, `ibm-3279`, `green`, `amber`, `white`, `rgb-15khz`,
`composite`, `rf`, `vga` and `svga`) with physical bezel geometry,
4:3 retro SVG monitor housings (`web/monitor_svg.js`), horizontal chroma
bleed and two aspect modes (`4:3` with internal blackspace padding and
`fit-browser` full-stage resize). Exported pages expose external JavaScript
control on
`section.thPlayer` and `window.THPlayer`, including live `attachStream`
with bezel and barrel-curvature pointer unprojection.

Setting `HtmlOptions::embed_filter` to `false` (`no_filter = true` in
`th_html_export_opts`) omits `web/search_worker.js` and `web/search.js`
from the exported HTML page, saving over 25 KiB before the
packing change in A37. Building `libth` without the default `log-filter` Cargo feature
compiles `rec::native_player` without `search::Search`. When `log-filter`
is enabled, `scan_source` also traverses standalone `.th5` files and
in-memory bundles that have no `.thst` archive.

`rec::bundle` turns a compiled player executable into a self-contained
recording binary in two ways. Structured export appends `[.th5][optional
.thst][BundleOptions]` followed by a 32-byte footer (`th5_len: u64`,
`thst_len: u64`, `opts_len: u32`, `crc32c: u32`, magic `THBIN006`). Raw
concatenation (`cat runner session.th5 > out`) is also recognized when a
trailing `THREC005` stream and its chunk records or `THIX` index reach
exact end-of-file.

### A37. Selectable HTML displays and camera

Exporters can bound the fixed cost of a standalone player. The build
packs the reader, common code, search, CRT renderer, individual SVG cases
and player into independent Zstandard frames. The exporter concatenates
the selected frames and the browser decodes them with the existing
decoder. Only build inputs supply code. Presentation cues, title and
recording data stay separate. Recording and bundle formats are unchanged.

In `rec::html`, `HtmlOptions.views` is a bit mask. `parse_views` accepts
a comma-separated list of `terminal` (1), `classic` (2), `studio` (4)
and `wide` (8), or `all` (15). Unknown bits are invalid. Zero selects
terminal and classic, or terminal and wide for 16:9. The C interface
adds `th_html_views` (zero on parse failure) and
`th_play_export_html_views_fd` (explicit mask). The existing options
structure and entry points keep their ABI. Terminal alone omits the CRT
renderer. Search remains independently selectable with `embed_filter`.

Classic and Studio use 4:3 apertures. Wide uses 16:9. Fixed apertures
preserve screen cell proportions within a 93% by 91% safe area. The
camera projects the front and one reversible side together. Zooming
does not reflow text. Without WebGL the case remains available with
simpler CSS effects. The existing fit-browser mode hides the case.

Each section's `thPlayer.getViews()` lists its choices. `setScene` takes
optional `view`, `angle` (degrees from -42 to 42), `zoom` (0 for the
whole monitor, 1 for the glass) and `duration` (seconds). An unavailable
view returns false. A presentation's `scene` action takes the same fields.

For the 3,550-byte Backmux player-demo/nyan.th5 sample, default playback
settings produced 249,632 bytes at 8bea837. With the same recording the
packed default at 733884b was 99,661 bytes, all views 101,950 bytes
and terminal alone 80,649 bytes. With the expanded jog control these
measure 100,365, 102,658 and 81,357 bytes respectively. Omitting search
from terminal saves 10,814 bytes.

### A38. Compact terminal mouse layer and spline reconstruction

Format 6 adds an optional cell-coordinate mouse layer (`rec::mouse`,
`web/mouse.js`) that shares one representation between archived `THK6`
recordings and live `THSTRM06` return traffic. When no mouse state is
active (`!valid && held == 0 && mods == 0`), slice keyframes omit all
mouse checkpoint bytes and idle beats emit zero mouse move bytes, keeping
non-mouse recordings bit-identical to A37.

Acquisition omits only consecutive motion reports whose zero-based cell
`(x, y)`, canonical held-button state and Shift/Alt/Ctrl modifiers match
the active valid state. Intermediate cells, returns to a prior cell,
discrete presses and releases, individual wheel ticks and modifier
transitions on stationary holds are retained. When multiple buttons are
held simultaneously, motion control bytes canonicalize `btn` to the lowest
held button (`0` left, `1` middle, `2` right; `3` when none is held).
`OP_RESIZE` preserves the coordinate reference unclamped.

At most one `OP_MOUSE` (`248`) move is written per active 62.5 ms beat,
outside `OP_ONE`, so `moves_in_beat` is unaffected. Its payload is
`varint(N)` (`1 <= N <= 4096`), `N` control bytes, `N` X nibbles followed
continuously by `N` Y nibbles packed low-nibble-first (`N` bytes), and
`E` little-endian `u16` escape coordinates in event order (`X` before `Y`
within an event), costing `varint_bytes(N) + 2N + 2E` raw bytes. Control
bits `0..1` select button or four-way wheel direction, bit `2` release,
bit `3` motion, bit `4` wheel, bit `5` Shift, bit `6` Alt and bit `7`
Ctrl; only the 14 defined low-5-bit patterns (`0x00..=0x02`,
`0x04..=0x06`, `0x08..=0x0B`, `0x10..=0x13`) are valid. Axis deltas `-7..=7`
map to ZigZag nibbles `0..=14` and `15` escapes to an absolute `u16`; the
first event after reset escapes both axes.

Keyframe header flags bit `7` (`0x80`) gates a 5-byte mouse checkpoint
(`valid | (held << 1) | (mods << 4)`, followed by little-endian `x: u16`
and `y: u16`, written immediately after optional `extra` bytes) on full
keyframes when mouse state is active and on diff keyframes when mouse
state differs from the base full keyframe. Over `THSTRM06`, `InputEvent`
subtag `5` (`MouseBatch`) carries the same compact payload per input
source via `MouseLink` (`thStream.createMouseLink`). `\0BM6T` byte `5`
keeps bit `1` set whenever mouse tracking is active while bits `3..4`
distinguish DEC `1000` (`0`), `1002` (`1`) and `1003` (`2`), and bit `5`
marks compositor ownership.

For a beat at `T` with `N` events, zero-based event `i` sits at
`T + i * 62.5 ms / N` at cell center `(x + 0.5, y + 0.5)`. Connected
motion knots separated by at most two beats (`125 ms`) are interpolated
with time-reversal-symmetric Fritsch–Carlson monotone cubic Hermite
splines (`Playhead::mouse_at`, `th_play_mouse`, `recording.mouseAt`),
preventing cell-row overshoot on sharp turns and holding stationary across
longer pauses and discrete clicks or wheel ticks at every playback speed
from `-100x` to `+100x` (including `0.0001x`).

### A39. Chaptered HTML, display controls and optional input modules

A38 remains the recording and return channel format. A39 changes the
export container and player. Several clips share one set of controls,
theme and scripts. Rust callers write `Recording::export_chapter` in order,
with `(index, count, name)`. C callers use `th_play_export_chapter_fd`
with those three arguments after the A37 arguments. Use one output file
and the same theme and player options throughout. Each call borrows one
recording and its optional archive only for the call. The first call
writes the opening markup and the last writes the scripts. Discard a
partial file on error. The existing single-recording API still works.

Indices start at zero and must be less than count. Each head gives the
local time range and origin, widths, agent and mouse flags, and an optional
JSON-escaped name. Empty names display as Chapter 1, Chapter 2 and so on.
`data-th-seg` associates chunks and lines with the corresponding head.
Chapter intervals are contiguous. A boundary belongs to the following
chapter, and the last frame is reachable at the end of the timeline.
Search and history use the active clip. Seeking, reverse playback, jog
and loop use elapsed time across the full list.

The LCD view adds bit 16 to A37. `all` now means 31. Only 16:9 LCD
presets support automatic rotation. Manual pivot ranges from −90 to +90
degrees on those stands. The LCD uses a circular arc whose radius is
specified in millimeters. A zero radius selects a flat display. The
bezel, terminal image and pointer use the same projection. Hit testing
intersects the viewing ray with the curved surface. CRT auto selection
cuts between the available 4:3 and 16:9 cases. The display controls emit
cancelable `th:control` events. Chapter changes emit `th:chapter`.

The low seven controls bits keep their meanings. Bit 7 (`TH_HTML_STREAM`)
includes the live client and mouse encoder. Bit 8 (`TH_HTML_NO_POINTER`)
omits the trajectory and pointer overlay. The decoder can always read
mouse-bearing chunks. These flags preserve the size of the options struct.

The module costs below were measured from the source bytes before packing
and the separate level-18 frames built by build.rs, before base64.

| Module | Source bytes | Frame bytes |
| --- | ---: | ---: |
| LCD and its stylesheet | 20,430 | 7,562 |
| Shared monitor buttons and stylesheet | 890 | 556 |
| Trajectory and pointer | 9,815 | 3,539 |
| Mouse encoder and live client | 30,920 | 7,591 |

Grouping moves for live display changes packet boundaries only. A discrete
event flushes the pending motion in order. The archive still stores every
retained event in its original beat. A38 assigns equal intervals within
each beat to save the timing column. Event order and cells are exact.
Individual sub-beat times and the path between cells are estimates.

### A40. Viewer scroll bounds and projected cells

This changes playback composition only. It adds zero bytes to a recording
and leaves file and transport versions unchanged. An application may
redraw only the rows above its prompt even when the terminal owns history.
With BM6T mouse reporting off, a full-width scroll starting at row zero
moves the entire viewport during history inspection, including any footer.
A single full-width region below a fixed header retains its vertical
bounds. With mouse reporting on, keep the recorded rectangles and resolve
overlaps to the smallest active region under the pointer.

The native and browser playback tests apply the same forward, reverse and
resized-footer sequence with both ownership states. They compare displaced
rows against the recorded history, the remainder against the corresponding
shifted source rows and all outside cells against the original frame.

The HTML player uses a shared inverse projection for wheel, scoped search
and live input. `cellAt` rejects coordinates outside the grid. `getRegions`,
`scrollAt` and `getRowText` expose the composed view. [PLAYER.md](PLAYER.md)
defines the controls and host interface.

### A41. Manual camera and wheel focus

This supersedes the original scene zoom mapping. The player uses
`2 ** zoom` magnification over −1 through 2. The wheel keeps the point
under the cursor fixed. Click a region with history to scroll it and
click outside it to return to zoom. Search and live input take precedence.
Manual movement keeps the projection scale fixed. The automatic LCD
reveal has its own transition. See [PLAYER.md](PLAYER.md) for the controls.

The recording and transport bytes stay unchanged. A38 still determines
the path between recorded cells. On the same demo input, the complete
HTML with all views grew from 119,270 to 121,300 bytes. The minimal
terminal export grew from 70,299 to 71,509 bytes.

### A42. Recorded pointer display and physical controls

A38 still defines the bytes and the reference sampler. The HTML overlay
uses a separate display curve because aiming at every cell center makes
diagonal sweeps alternate between horizontal and vertical movement.

Keep the ordered events and times from A38. Within a connected run,
reduce changes in velocity by adjusting each interior position by at most
0.475 cell per axis. Keep the endpoints fixed. Evaluate a Catmull–Rom
spline in recording time. At each interior point use the secant through
its two neighbors as the tangent. Use zero end tangents. Anchor every
press, release and wheel tick at its cell center. Hold across gaps over
125 ms. At a 15-second boundary, the display may read the next target
without advancing the decoder or applying the next action early.

The LCD reuses the projected texture for pointer-only frames. Physical
keys have a stationary socket and a recessed cap. Only monitor exports
include the shared button module. A39 lists current module sizes. The
same complete demo input now yields 122,772 bytes with all views and
71,513 bytes with only the terminal, without search or pointer playback.

### A43. Playback within a short final beat

A standalone player distributes the final beat's moves over the available
recorded interval. Use the selected run's end, the next chunk start or the
clean file end if any of these falls inside that beat. At the end show the
complete beat. A pause preserves the current position. This also applies
when seeking backward while paused.

The archive reader already maps partial spans to a complete beat in
`th_reader_beat_time`. The C playback and archive search paths use that
clock directly. Scaling twice would reveal later output too early.
Whole-beat seeks, exact move ordinals, stream bytes and file versions
remain unchanged.

### A44. Ordinary writes and motion search

Use `Recorder::begin_ordered` or `th_rec_ordered_begin` for ordinary screen
output. Keep it open across reads and close it with `try_end_change` or
`th_rec_change_end` at the publication deadline. The writer compares each
incoming cell with the staged cell at that position. It omits identical
writes, retains transient glyphs and emits contiguous runs in arrival order.
A later write that restores a cell leaves the earlier write observable.
The adapter supplies the resting cursor. Synchronized updates still use A20.

The writer checks the final rows for motion before applying the mutations.
A BM6R marker and restoration of the prior metadata form one atomic move
before the cell writes. The marker lets a reader find displaced text without
replacing intermediate writes with a single scroll. Explicit scrolls still
use OP_SCROLL_ROWS. A beat change, a control that needs the committed screen
or the next write after 65,536 queued mutations starts another comparison.
The THK6 opcodes, envelopes and exact seek units are unchanged.

Run `cargo run --release --example ordered_cost` to measure 128 beats on
an 80 by 16 screen. The initial Linux run measured 6,358 raw chunk bytes
and 438 µs of recorder CPU for 1,536 spinner writes, down from 9,430 bytes
and 1,063 µs with one atomic update per step. Redrawing mostly unchanged
rows took 9,832 bytes and 30,495 µs for 177,024 input bytes. Dense redraws
took 142,104 bytes and 34,285 µs versus 138,296 bytes and 38,935 µs in
atomic mode. These CPU medians exclude compression and transport.

### A45. Finishing a live stream

A subscriber can receive its first sealed chunk before it receives any
live tail, or receive more moves at seal time. Keep the starting offset
from bootstrap. When a seal matches the open chunk, consume the remaining
body bytes from the last delivered offset before archiving the record.
Keep the complete standalone chunk for cold readers.

A35 packet compression applies to uncompressed sealed records too. Check
the decoded size limit before sending. On the A44 dense redraw fixture,
level 1 reduced the complete stream from 174,890 bytes to 38,472 bytes.
With compression disabled the same packets use 287,792 bytes, including
both the live deltas and the complete archive chunk.

### A46. Closing an already published run

When a closed run has no changes to the archive length, index roots,
observation ordinal or time, a final commit flushes storage and retains the
last commit locator. This saves 120 bytes per redundant close. The size
test with one empty logical span now writes 840 bytes instead of 960.

### A47. Playing a logical edit one glyph at a time

A single read can append a whole line. Showing the edit in one step hid
the intermediate text even at 0.001×. Keep the version intervals in A19.
Within each interval, compare the old and new styled glyphs, excluding
their common prefix and suffix. Spread the inserted glyphs evenly across
the interval. Each replaces one removed glyph while any remain. Retain
the old suffix and reflow the visible text at the playback width. A visible
cursor follows the inserted glyphs. At the interval end use the complete
version, including its recorded cursor and line ending.

This is a display rule. It adds no bytes to the recording. A cut, search
result or reference still identifies a complete version. Timing within
an edit is reconstructed. A version alone cannot recover the order of
disjoint writes that were already combined during capture.

### A48. Live terminal scrollback

Apply A40 to live pane history. Previously the last scroll rectangle
could pin an input prompt in place while a user inspected terminal
history. For a full-width scroll beginning at row zero, use the entire
pane when mouse reporting is off. When reporting is on, keep the recorded
bounds. A region below a fixed header retains its bounds in either case.
Use the selected frame's reporting flag when seeking in either direction.
The change affects only the view. It adds no recording or transport bytes.

### A49. Width fitting for terminal history in HTML

A tall recording could make text unreadable because the player reduced
the font until every row fit. Fit the recorded columns to the terminal
width or monitor aperture when primary history includes a full-width
scroll from row zero and the application has mouse reporting off.
Show as many complete rows as fit, with at least one visible row.
The initial view ends at the bottom. Scrolling up reveals the upper
grid rows and then the displaced rows in order. Keep the recorded
grid intact. Use visible coordinates for hit testing and cursor display.

Preserve full-grid fitting for search, alternate screens
and mouse reporting. The line font control still governs logical text.
This changes presentation only. The archive and transport are unchanged.

### A50. Visible live rows during terminal scrollback

After a successful scrollback count or view, `th_play_scrollback_terminal`
reports whether the primary screen uses terminal history from row zero
with mouse reporting off. A pane can retain displaced rows from the archive
and update the visible primary rows from its live emulator. The query
reads the last selection and does no file I/O. It adds no recording bytes.

### A51. Interior redraws during terminal scrolling

On a primary screen with mouse reporting off, an explicit upward scroll
from row zero establishes terminal history. While that is the latest
explicit upward scroll, inferred motion starting below row zero updates
the screen without replacing terminal history or adding rows to it.
An explicit scroll below a fixed header can still establish its own
bounds. Apply the rule within the current application, using the reporting
mode at the selected frame. Preserve the recorded motion for playback.

An inline application's redraw moved seven rows inside the bottom ten
rows of a 34-row screen. The live reader exposed only those seven rows
for 6.75 seconds. The corrected reader keeps 9,298 rows available during
the redraw and 9,299 after the next terminal scroll. The live, native
and browser readers use the existing scroll index. The recording and
transport sizes are unchanged.

### A52. Ordered text edits and repeated screen writes

The THST archive header requires version 5. Readers and appenders reject other versions.
Screen files retain the THREC005 envelope and require THK6 chunks.
These identifiers describe separate files. Use an updated reader for sealed chunks with the overwrite flag.

#### Logical history

This amendment replaces the logical slab and logical index leaf layouts.
One edit previously required a 75-byte revision and two 32-byte index entries, before glyph metadata.
Group successive edits into bounded blocks. Each block decodes independently.
Preserve observation times and ordinals so writes within a 62.5 ms beat remain distinguishable.

Use unsigned base-128 varints for counts and columns unless a field specifies another type.
A column starts with its first value. Subtract successive values from their successors modulo 2^64.
Encode each signed difference with ZigZag. A run header holds twice the run length plus a repeat bit.
A set bit means one difference repeats throughout the run. Otherwise read one difference per step.
Require positive runs totaling exactly the remaining count.

A SIDECAR_SLAB has one page, a tag byte, a count from 1 through 2,048 and the corresponding payload.
A reference holds the component offset in its high 48 bits and the zero-based slot in its low 16 bits.

| Tag | Payload in order |
| --- | --- |
| 4 | For each link, a u32 identifier, parameter blob and URI blob |
| 5 | Text leaves as described below |
| 6 | Ten columns for line, revision, run, span, first and observed nanoseconds, ordinal, source × 4 + ending, cursor + 1 and text root |
| 7 | Per node, height byte, child count, then columns for child references, byte counts and glyph counts |
| 8 | One external leaf with a TEXT_BYTES component offset followed by the leaf fields |

The cursor column wraps the absent cursor to zero. Ordinals increase strictly and observation times never decrease within each revision block.
Nodes have at most 128 children each and 8,192 children per block.
Logical index leaves in trees 3 and 4 use flag 1 and up to 2,048 entries.
Write four columns for both key parts, target and auxiliary value. Other nodes retain their layout.

Each text block starts with columns for glyph counts and theme identifiers.
Allow up to 256 glyphs per leaf, 8,192 per block and 65,536 decoded inline text bytes per block.
One column across all glyphs holds four times the byte length plus the cell width.
Style runs encode twice the count plus a bit indicating whether a 24-byte style follows. Otherwise use the default style.
Two more columns give the change start and byte count for each leaf.

A zero start stores independent bytes. The first leaf starts this way.
Other starts are one-based offsets into the preceding leaf.
Zero-extend both texts to the larger length and XOR the changed byte range.
Derive the new length from glyph lengths and require any discarded bytes to be zero after decoding.
Concatenate changes in leaf order. Store a period followed by bytes through the end of the block.
Period zero means literal bytes. Otherwise repeat the last period until the change counts are satisfied.
An external leaf has zero start and length fields and omits the period and inline data.

#### Spatial history

An anchor may use three u32 values for zero, columns and rows.
This represents the default state with every row in both buffers marked ROW_SPATIAL.
Limit this marker to 65,536 cells per grid. Larger grids use ordinary anchors.
Apply A13 to the size of the full anchor. At 80 columns and 16 rows the marker takes 12 bytes and represents 8,199 bytes.

In the THK6 trailer, bit 7 of the slice count signals a packed body.
Leave the remaining bits and the move address space unchanged.
Use this encoding only when it saves bytes. Start with the expanded byte count.
Write a literal length and its bytes, including the glyph before the first overwrite.
Follow each nonfinal literal with an overwrite count, period and that many period bytes.
Each overwrite emits a leftward step of one cell and a page-relative glyph.
XOR the preceding glyph byte with the next cyclic delta to recover the glyph.
Require at least four overwrites, a period from one through the count and glyph bytes below 224.
End with a literal, possibly empty. Bound expansion to 128 times the stored body length plus 65,536 bytes and at most 1 GiB.
Expand before seeking, searching or matching a live tail to the sealed chunk.
Live THSTRM06 tail deltas still carry individual moves. This size reduction applies when sealing.

#### Measurements

Backmux recorded 80 × 16 terminals. The table counts both files with every Zstandard page and chunk expanded, including indexes and framing.
Input counts bytes delivered to the terminal, including control sequences.
The first build used Backmux ed38d711 and libth f898add. The second used adapter 8a888229 with libth cfcb8e3.

| Workload | Input bytes | Earlier pair | New pair |
| --- | ---: | ---: | ---: |
| 128 lines | 6,400 | 197,757 | 2,935 |
| 1,536 console spinner steps | 3,072 | 302,758 | 2,542 |
| 1,536 screen spinner steps | 3,078 | 17,521 | 2,192 |

The corresponding random overwrite inputs produced 4,073 and 3,680 bytes.
Fixed archive overhead can outweigh savings on short, irregular recordings.

A separate release benchmark wrote 1,536 same-time single-glyph edits into memory, then read every revision in reverse.
Median elapsed times over five runs on Linux x86-64 fell from 2.04 to 0.89 ms for writing.
Reverse reads fell from 14.70 to 0.52 ms. These times exclude the Backmux adapter and disk I/O.

### A53. Recorded mouse endpoints and playback time

The recorder samples one mouse endpoint per active 62.5 ms beat.
This amendment replaces the recording and interpolation rules in A38 and A42.
It preserves the OP_MOUSE byte layout, mouse checkpoints and the live input protocol.
An application still receives the original reports through the return channel.

#### Sampling and shutdown

1. Retain the last motion in a beat. Omit a return to the same cell with unchanged buttons and modifiers.
2. A button action replaces preceding motion. Keep the action at its own cell.
3. Pair a press and matching release at the same cell within the beat as one click. Store both control bytes in one block.
4. Defer subsequent movement or another action to the next available beat. A release in another cell has its own endpoint.
5. Sample consecutive wheel reports at the final reported position and direction. Keep at most 4,096 pending reports. Reject overflow with a budget error.

The deadline is the end of the earliest pending beat on the recorder clock.
The Rust method `mouse_deadline_ns` returns None while idle. The C function `th_rec_mouse_deadline_ns` returns UINT64_MAX while idle.
After each deadline, flush completed beats and check for another deadline.
Before finishing, obtain the common end time with `mouse_end_ns(now_ns)` or `th_rec_mouse_end_ns(r, now_ns)`.
Use that value for the screen file, companion archive and live end packet.
If the last queued beat has started, preserve the stop time. Otherwise extend playback through the last deferred beat.
For example, a press, release elsewhere and wheel report at once can occupy three beats even on immediate exit.

#### Playback

Apply the button state at beat end. A short final beat reaches its endpoint at the recording end.
For blocks with multiple reports, apply the controls in order and use the final position.
Keep mouse time independent of character writes. The visible pointer and the native reader use the same cubic Bézier curve.
At a slice boundary, start at the checkpoint position and recover the last control and action age from the preceding slice when needed.

Hold a position across a gap until two beats before the next endpoint.
Keep actions, holds and slice endpoints fixed at their cell centers.
At each interior motion sample, interpolate linearly between its neighbors at the sample time.
Move the center halfway toward that estimate, limited to 0.45 cell per axis.
Use the secant through the adjusted neighbors as the derivative on each axis.
Limit its magnitude to three times the smaller adjacent speed on that axis.
Use zero for direction changes, holds, actions and slice endpoints.
For a segment lasting h seconds, offset the first control point by h/3 times the starting derivative.
Offset the second control point backwards from the endpoint by h/3 times the ending derivative.

#### Measurements

Run `cargo run --release -p libth --example pointer_cost` on Linux.
The fixture sweeps row six of an 80 × 16 grid over 128 beats.
The table compares e7f1821 and 74176b0 on Linux x86-64. Each size includes the sealed THK6 chunk before Zstandard.
Times are median process CPU times for staging and sealing over 31 runs.

| Reports per beat | Earlier bytes | Current bytes | Earlier µs | Current µs |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 733 | 733 | 49 | 48 |
| 32 | 8,669 | 955 | 108 | 87 |
| 256 | 66,141 | 961 | 576 | 401 |

The native and browser tests compare forward, backward and scattered samples across a slice boundary.
The capture tests compare 9,600 motion reports in one beat with the same final position reported once.
Both recordings contain identical bytes.
