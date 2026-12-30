# Native recording interface

The [Pinot specification](../../docs/pinotcord-spec.md#native-scrollback-and-retrieval) defines Format 8. This amendment covers [th_rec.h](include/th_rec.h). It adds no archive fields, sidecar, wire message or change to the recording rules.

## Playback and search

Opening a chunk directory or a linked recording starts with a window at the tail. Timestamps and logical search hits stay absolute. A seek selects a chunk by time and includes the necessary picture, logical and undo dependencies. Incremental refresh retains unchanged index entries and verified chunks. Full export requests the whole archive. The synchronous size and count functions request the exact history through the selected beat. A full history search needs that prefix too.

## Console scrollback

A single consumer owns a `th_scroll_worker`. The worker borrows a linked I/O context exclusively until free, or owns a copy of a local path. It owns the mutable player, decoder, index and a six-entry decoded chunk cache. It retains a tail window and one older player, plus row bounds for visited windows. The initial dependency span can exceed the cache when decoding needs an older anchor or edit target.

- `th_scroll_layout` transfers an optional immutable snapshot. Its release callback runs exactly once on either thread. Only the worker may call the probe and render callbacks. The player loan ends when probe returns. The render callback fills a page of host cells, including the first row's continuation flag.
- `th_scroll_fd` borrows a nonblocking poll descriptor while work is pending. After POLLIN, `th_scroll_take` publishes one matching result, returns zero for a stale or absent completion, or returns a negative error. A newer request cancels an obsolete jump. Requests and completions each have one slot.
- `count` includes one provisional row per omitted logical line. `head_rows` identifies the measured prefix from Home. Newly discovered continuations extend the gap between that prefix and the measured suffix. `overlap` counts rows shared with the captured ring.
- `th_scroll_page` takes the distance above the bottom and a writable buffer of the published geometry. It copies a complete hit or leaves the destination unchanged on a miss. The worker retains twelve immutable pages, prefetches up to two in each direction and includes pages at the join. The host retains its last frame until a hit.
- `th_scroll_cancel` cancels outstanding work and keeps the worker available. `th_scroll_free` cancels, joins and releases descriptors. The delay argument to creation is zero in production.
- `th_scroll_stats` reports cumulative worker counters through the latest publication and copies to the consumer. Byte counters cover explicit reads, zstd output and instrumented buffers. They exclude allocator internals and third-party scratch space. CPU time uses the worker thread clock. Tests time compositor calls separately.

## Measurement

In `localized_scrollback_visits_only_requested_chunks`, the same 24 × 128 ASCII page from 32 sealed chunks took 327,712 bytes of reads and 416,778 bytes of decompression, down from 5,243,730 and 6,668,284 for the eager reader. The window visited 32 of 512 records and indexed 3,200 of 51,200 lines. A linked reader requested 329,504 bytes including 32 length/header pairs. See the [comparison with 16 chunks](../../docs/pinotcord-spec.md#native-scrollback-and-retrieval).
