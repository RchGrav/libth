# Native recording interface

The [Pinot specification](../../docs/pinotcord-spec.md#native-scrollback-and-retrieval) defines Format 8. This amendment covers [th_rec.h](include/th_rec.h). It adds no archive fields, sidecar, wire message or change to the recording rules.

## Playback and search

Synchronous open and an untargeted loader open start at the tail. Timestamps and logical search hits stay absolute. A seek selects a chunk by time and includes the necessary picture, logical and undo dependencies. Incremental refresh retains unchanged index entries and verified chunks. Full export requests the whole archive. The synchronous size and count functions request the exact history through the selected beat. A full history search needs that prefix too.

The local `th_play_loader` picks the run and decodes its target on one cancellable worker. A nonzero `th_play_loader_open` argument selects the run and starts at its beginning. With `th_play_loader_open_at`, run zero selects the latest run, time zero selects the tail, and rows zero uses recorded geometry. A window covers the minimum logical history needed across its requested frames, including resizes, truncations and the supplied viewport height. Synchronous fill can widen this window on demand.

Before a local seek or wheel step, check `th_play_window_ready` with the absolute timestamp, height and requested scroll offset. On a miss, `th_play_loader_seek` shares the immutable directory and a bounded set of decoded chunk references. The worker widens for older rows. A refresh request probes directory and tail metadata, returning zero on no change. A changed directory is reindexed on the worker. Each submission supersedes the previous generation. Wait on the loader fd and take the matching owned handle before seeking and filling it. The previous handle stays usable meanwhile. Free cancels and retires the worker through the same drain barrier as scrollback. The compositor uses `th_play_idle_resident` to take a normal transport step if idle skipping would require cold data.

The recorder preserves the overlapping alternate grid on resize until the application repaints, marks a wide glyph clipped at the right edge as one column and publishes the resized picture with its cursor. Existing captures are unchanged. Format 8 and PNCH008 remain unchanged.

## Console scrollback

One consumer thread creates, uses and frees each `th_scroll_worker`. The worker copies a local path or uses a linked stream. It owns the mutable player, decoder, index and a six-entry decoded chunk cache. It retains a tail window and one older player, plus row bounds for visited windows. The initial dependency span can exceed the cache when decoding needs an older anchor or edit target.

- `th_scroll_layout` transfers an optional immutable snapshot. Its release callback runs exactly once on either thread. Only the worker may call the probe and render callbacks. The player loan ends when probe returns. The render callback fills a page of host cells, including the first row's continuation flag.
- `th_scroll_prewarm` uses the same ownership rules as layout. It prepares the first step from live with the measured overlap. A page hit starts normal neighborhood prefetch.
- `th_scroll_fd` borrows a nonblocking poll descriptor while work is pending. After POLLIN, `th_scroll_take` publishes one matching result, returns zero for a stale or absent completion, or returns a negative error. A layout change or a jump beyond eight viewport heights cancels obsolete work. Nearby wheel requests retain one latest target while the active neighborhood finishes. Taking the completion starts that target and publishes the finished pages. Requests and completions each have one slot.
- `count` includes one provisional row per omitted logical line. `head_rows` identifies the measured prefix from Home. Newly discovered continuations extend the gap between that prefix and the measured suffix. `overlap` counts rows shared with the captured ring.
- `th_scroll_page` takes the distance above the bottom and a writable buffer of the published geometry. It copies a complete hit or leaves the destination unchanged on a miss. The worker retains twelve immutable pages, prefetches up to two in each direction and includes pages at the join. The host retains its last frame until a hit.
- The delay argument to creation is zero in production. Tests can inject a delay before a cache miss. In-flight I/O tests synchronize inside the callback itself.
- `th_scroll_stats` reports cumulative worker counters through the latest publication and copies to the consumer. Byte counters cover explicit reads, zstd output and instrumented buffers. They exclude allocator internals and third-party scratch space. CPU time uses the worker thread clock. Tests time compositor calls separately.

### Cancellation and ownership

`th_scroll_cancel` invalidates the current request and preserves published local pages. A local worker can accept another request. `th_scroll_free` also cancels implicitly and immediately invalidates the handle and borrowed wake descriptor. Neither call waits for I/O, decoding or a join. The worker keeps the pipe reader alive through its last possible write. It releases resources before handing its join handle to a monitor shared by overlapping workers on that consumer thread. The monitor exits when the last worker finishes.

- `th_scroll_new_owned` copies the linked callbacks and takes ownership of `io->ctx` on success. On failure the caller still owns it. The first cancel or free calls the nonblocking cancel hook once on the consumer thread. It must safely interrupt concurrent I/O and leave the context intact. Cancellation is terminal for this stream. Only free may follow. After free hands off ownership and all callbacks return, the worker calls release exactly once.
- **Changed lifetime for borrowed streams.** With `th_scroll_new`, the host must now keep `io->ctx` exclusively available through `th_scroll_drain`. A callback that cannot be interrupted can continue after free. Keep callback code loaded through drain.
- `th_scroll_drain` is a blocking shutdown barrier. Call it on the creating thread after freeing **all** of its workers, outside the compositor loop. It joins the monitor and every worker in the group. Free all handles before the creating thread exits.

## Measurement

The 32-chunk loader regression covers the first picture, forward and reverse seeks, a 23 × 160 viewport, scrolling and a 33rd chunk appended during playback. The caller reads zero chunk bytes and decodes zero chunks. The full-reader oracle compares row metadata, cells, attributes and cursor across ED 3 and resizes. In a macOS run, 30 three-row inputs at 2 ms intervals produced five publications and 25 hits before the gesture ended.

In `localized_scrollback_visits_only_requested_chunks`, the same 24 × 128 ASCII page from 32 sealed chunks took 327,712 bytes of reads and 416,778 bytes of decompression, down from 5,243,730 and 6,668,284 for the eager reader. The window visited 32 of 512 records and indexed 3,200 of 51,200 lines. A linked reader requested 329,504 bytes including 32 length/header pairs. See the [comparison with 16 chunks](../../docs/pinotcord-spec.md#native-scrollback-and-retrieval).

The [in-flight C test](../../tests/scroll_cancel_io_test.h) times cancellation after entry into a 300 ms size callback. The previous Linux review probe measured 300.228 ms in cancel and free. In a macOS arm64 run both calls together took 1 µs, with 301.556 ms through the separate drain. The callback was allowed to finish. With an owned interruptible stream the same run measured 11 µs and 256 µs respectively. These are individual runs on different hosts. The regression limit is 5 ms for cancellation and free.
