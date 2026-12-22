/* libth, recording format 6: terminal moves between keyframes.
 * SPEC.md describes the format.
 *
 * Every pointer is null or valid. A null pointer where one is needed
 * gives TH_ERR_INVALID_ARG. Times are nanoseconds on one clock and never
 * go back. A th_rec or a th_play is used from one thread at a time. */
#ifndef TH_REC_H
#define TH_REC_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "th.h"

#ifdef __cplusplus
extern "C" {
#endif

/* Zero selects the default color and 1 + n selects palette color n.
 * Use th_rec_palette to map RGB input to the nearest palette entry. */
#define TH_REC_COLOR_DEFAULT 0u
#define TH_REC_COLOR_INDEXED(n) (1u + (uint32_t)(n))
uint32_t th_rec_palette(uint8_t red, uint8_t green, uint8_t blue);

/* attr: bits 0-7 bold, faint, italic, blink, reverse, conceal, strike,
 * overline; bits 8-10 the underline type (0 none); bits 12-13 the cell's
 * width in columns (0 for the second half of a wide character). */
#define TH_REC_ATTR_UNDERLINE(kind) ((uint32_t)(kind) << 8)
#define TH_REC_ATTR_WIDTH(columns) ((uint32_t)(columns) << 12)

/* Cursor flags: 1 shown, 2 blinks, then the shape: 0 block, 4 underline,
 * 8 bar. */

typedef struct {
    const uint8_t *text; /* UTF-8, with combining marks; not terminated */
    size_t text_len;     /* 0 for an empty cell */
    uint32_t fg, bg, attr, underline_color, link;
} th_rec_cell;

typedef struct th_rec th_rec;
typedef struct th_play th_play;

/* Recording. Report each change as it happens, in order; then th_rec_flush.
 * A write that changes nothing is not recorded. While nothing changes,
 * nothing is written.
 *
 * `level`: the Zstandard level for a closed chunk. A chunk closes once in
 * four minutes and is compressed on its own thread. */
th_status th_rec_create(const char *file, uint16_t rows, uint16_t cols, uint64_t origin_ns,
                        int level, th_rec **out);
/* Goes on in a recording that ended, cleanly or not, or starts one if
 * there is no file. The screen starts empty. The new part starts at
 * now_ns, or where the old part ends if that is later. */
th_status th_rec_append(const char *file, uint16_t rows, uint16_t cols, uint64_t now_ns,
                        int level, th_rec **out);
/* Record further changes on this clock. A recovered recording can
 * advance the origin beyond the requested append time. */
th_status th_rec_run_start(const th_rec *r, uint64_t *start);
th_status th_rec_write(th_rec *r, uint64_t now_ns, uint16_t row, uint16_t col,
                       const th_rec_cell *cells, size_t count);
th_status th_rec_cursor(th_rec *r, uint64_t now_ns, uint16_t row, uint16_t col);
th_status th_rec_cursor_flags(th_rec *r, uint64_t now_ns, uint8_t flags);
/* Rows top..=bottom move up by rows_up, or down when it is negative. The
 * rows that open are empty. */
th_status th_rec_scroll_rows(th_rec *r, uint64_t now_ns, uint16_t top, uint16_t bottom, int32_t rows_up, uint64_t wraps);
th_status th_rec_scroll(th_rec *r, uint64_t now_ns, uint16_t top, uint16_t bottom, int32_t rows_up);
th_status th_rec_resize(th_rec *r, uint64_t now_ns, uint16_t rows, uint16_t cols);
th_status th_rec_screen(th_rec *r, uint64_t now_ns, int alternate);
/* State that is not cells, such as a title: the host's own bytes. */
th_status th_rec_extra(th_rec *r, uint64_t now_ns, const uint8_t *data, size_t len);
th_status th_rec_bell(th_rec *r, uint64_t now_ns);
/* Terminal cell-coordinate mouse report (Format 6 mouse layer):
 * bits 0-1 button (0 left, 1 middle, 2 right, 3 none) or wheel (0 up, 1 down, 2 left, 3 right);
 * bit 2 release, bit 3 motion, bit 4 wheel, bit 5 Shift, bit 6 Alt, bit 7 Ctrl. */
th_status th_rec_mouse(th_rec *r, uint64_t now_ns, uint8_t ctrl, uint16_t col, uint16_t row);
/* Next pending mouse beat end on the now_ns clock, or UINT64_MAX if idle.
 * Flush at that deadline and check again for a deferred action or move. */
uint64_t th_rec_mouse_deadline_ns(th_rec *r);
/* Use the returned end time for the recording and its companion streams.
 * A deferred action may require a beat after the requested stop. */
uint64_t th_rec_mouse_end_ns(th_rec *r, uint64_t now_ns);
th_status th_rec_flush_mouse(th_rec *r, uint64_t now_ns);
/* The changes reported between th_rec_change_begin and th_rec_change_end
 * are one change: a player shows them at once, where it shows the other
 * changes of a beat one after another across the beat. Report a change a
 * host gathers, such as the screen after a synchronized update, as one. A
 * change still going on as its beat ends goes on as one change of the
 * next beat. */
th_status th_rec_change_begin(th_rec *r);
/* Compare rows across ordinary writes and preserve each changed cell in
 * arrival order. End with th_rec_change_end before a synchronized update. */
th_status th_rec_ordered_begin(th_rec *r);
th_status th_rec_change_end(th_rec *r);
/* The last moment of the beat before the one now_ns falls in, or now_ns
 * when that beat is the recording's first or the recording has reached it
 * already. A change recorded at that moment is in place as the beat
 * starts: a player spreads only the beat's own changes across it. */
th_status th_rec_before_beat(th_rec *r, uint64_t now_ns, uint64_t *out_ns);
/* Hands what was recorded to the file system. It does not force the disk. */
th_status th_rec_flush(th_rec *r);
th_status th_rec_sync(th_rec *r);
/* Ends the recording and frees `r`, whatever the status. */
th_status th_rec_finish(th_rec *r, uint64_t now_ns);
/* Frees `r` and leaves the files as a crash would. */
void th_rec_abort(th_rec *r);
/* After a crash: puts the chunks left beside the file into it. */
th_status th_rec_recover(const char *file, int level, int *recovered_out);

/* Spool mode, for a host that sends a recording to another machine. As
 * th_rec_create, but nothing is compressed and nothing is written to
 * `file` after its header: the open chunk is `file`.tail, as always, and
 * each closed chunk is `file`.chunk-<elapsed_ns:016x>-<index>. Elapsed
 * nanoseconds from origin_ns use 16 lowercase hex digits. The decimal
 * index starts at zero per recording. The host deletes the complete file
 * once the other machine has it. th_rec_finish adds the last chunk and
 * `file`.end, the end time (8 bytes, little endian). */
th_status th_rec_create_spool(const char *file, uint16_t rows, uint16_t cols, uint64_t origin_ns, th_rec **out);

/* Receiving a spool on this machine. `file` starts as a copy of the
 * spool's `file` (the header); the host keeps `file`.tail a copy of the
 * spool's tail, so the recording plays while it is made. th_rec_rx_chunk
 * takes the bytes of one chunk file, compresses them at `level` into
 * `file`, and removes `file`.tail when it held that chunk; a chunk already
 * in the file changes nothing. A chunk received but not yet in the file
 * when the host stopped is put in by the next th_rec_rx_open (or by
 * th_rec_recover). th_rec_rx_finish ends the file at the spool's end time
 * and frees `rx`; th_rec_rx_close frees it and leaves the file to go on. */
typedef struct th_rec_rx th_rec_rx;
th_status th_rec_rx_open(const char *file, int level, th_rec_rx **out);
th_status th_rec_rx_chunk(th_rec_rx *rx, const uint8_t *record, size_t len);
th_status th_rec_rx_finish(th_rec_rx *rx, uint64_t end_ns);
void th_rec_rx_close(th_rec_rx *rx);

/* Playing. A file may be open for recording while it is played. */
typedef struct {
    uint16_t rows, cols, cursor_row, cursor_col;
    uint8_t cursor_flags, alternate;
} th_play_screen;

th_status th_play_open(const char *file, th_play **out);
/* A recording read through calls in place of its files: one on another
 * machine, for one. File 0 is `file`, 1 `file`.closing, and 2 `file`.tail.
 * size: 0 with the file's size, or -1 when the file is not there. read_at:
 * 0 with all len bytes at offset, or -1. The calls are made while
 * th_play_open_io, th_play_refresh, and each seek run; ctx stays the
 * caller's. */
typedef struct {
    void *ctx;
    int (*size)(void *ctx, int file, uint64_t *size_out);
    int (*read_at)(void *ctx, int file, uint64_t offset, void *data, size_t len);
} th_play_io;
/* Linked Pinot reads. A list owns its descriptors until close. Each
 * file is exposed with a u64 LE length prefix. No disk copy is generated.
 * Reads borrow the caller's output buffer for the duration of the call.
 * th_play_open_chunks uses file 4 and borrows io->ctx until th_play_close. */
typedef struct th_chunk_list th_chunk_list;
th_chunk_list *th_chunks_open(const char *dir, uint64_t *size, uint64_t *generation);
bool th_chunks_read(const th_chunk_list *list, uint64_t at, void *buf, size_t len);
void th_chunks_close(th_chunk_list *list);
th_status th_play_open_chunks(const th_play_io *io, uint64_t size, th_play **out);
th_status th_play_open_io(const th_play_io *io, th_play **out);
/* The bytes of `file` before this offset never change: a reader that reads
 * them from far away may keep them. Past it, a file may be cut back and
 * written again (a new run, or a recovery). */
th_status th_play_kept_end(const th_play *p, uint64_t *offset_out);
void th_play_close(th_play *p);
th_status th_play_range(th_play *p, uint64_t *origin_ns_out, uint64_t *end_ns_out);
/* Limit the playback viewport, its scrollback, search frames and HTML
 * export to one recorded run. Run 0 selects the latest run. p may be null
 * for text alone. Both outputs are required. Reapply after a live refresh. */
th_status th_play_select_run(th_reader *r, th_play *p, uint64_t run, uint64_t *start, uint64_t *end);
/* Pass the time from th_reader_beat_time. Set spread for both playback
 * and pause inside a beat. Clear it to select the complete beat at the end. */
/* Set the traversal regime for subsequent seeks. Time is already scaled
 * by the transport. Direction follows successive absolute times. */
th_status th_play_set_shift(th_play *p, int shift);
th_status th_play_seek(th_play *p, uint64_t time_ns, bool spread);
/* Adjust an automatic playback step for IdleSkip. Threshold in beats, 0 off.
 * Time arguments and result are recording nanoseconds. On error return target. */
uint64_t th_play_idle_target(th_play *p, uint64_t at, uint64_t target,
                             uint64_t low, uint64_t high, uint16_t threshold);
th_status th_play_get_screen(const th_play *p, th_play_screen *out);
/* The cell's text is borrowed: good until the next seek on `p`. */
th_status th_play_get_cell(const th_play *p, uint16_t row, uint16_t col, th_rec_cell *out);
typedef struct {
    double x, y, since_discrete_sec;
    uint16_t col, row;
    uint8_t valid, held, mods, last_ctrl;
} th_play_mouse_sample;
th_status th_play_mouse(th_play *p, uint64_t time_ns, th_play_mouse_sample *out);
/* One HTML page that plays the recording with no server. `archive`: the
 * optional run index supplies the stop time. Playback and history come
 * from the screen moves. The 774-byte theme holds foreground, background
 * and 256 palette colors as RGB triples. Null selects the default theme.
 * Pass zero for both range endpoints to include the whole recording.
 * A negative level keeps existing compression for whole chunks.
 * `crt`: true to open the page with the CRT view turned on.
 * `cols`: terminal width in columns when no screen chunks exist, or 0. */
/* Write a self-contained THBIN006 archive. The caller retains the open fd. */
th_status th_play_archive_fd(th_play *p, const th_reader *reader, int fd);
th_status th_play_export_html(th_play *p, th_reader *archive, const char *page, const char *title,
                              const uint8_t *theme, uint64_t from_ns, uint64_t to_ns, int level, bool crt,
                              uint16_t cols);

/* Bitmask of visible controls in an exported HTML player. */
#define TH_HTML_CTRL_PLAYBACK  (1u << 0)
#define TH_HTML_CTRL_SCRUB     (1u << 1)
#define TH_HTML_CTRL_SPEED     (1u << 2)
#define TH_HTML_CTRL_JOG       (1u << 3)
#define TH_HTML_CTRL_FONT_SIZE (1u << 4)
#define TH_HTML_CTRL_TIME      (1u << 5)
#define TH_HTML_CTRL_CRT       (1u << 6)
#define TH_HTML_CTRL_ALL       0x7fu

/* Select the views to include. Zero includes terminal and classic. */
#define TH_VIEW_TERMINAL 1u
#define TH_VIEW_CLASSIC  2u
#define TH_VIEW_STUDIO   4u
#define TH_VIEW_WIDE     8u
#define TH_VIEW_LCD    16u
#define TH_VIEWS_ALL    31u
#define TH_HTML_STREAM 128u
#define TH_HTML_NO_POINTER 256u

/* Borrow list for this call. Return zero for an invalid selection. */
uint32_t th_html_views(const char *list);

/* Export options for th_play_export_html_opts_fd. */
typedef struct {
    double initial_speed;           /* initial playback rate in [-100, 100] */
    uint16_t initial_font;          /* 0 for Fit, else 8..128 */
    uint16_t cols;                  /* fallback terminal width in columns, or 0 */
    uint32_t controls;              /* TH_HTML_CTRL_* and optional TH_HTML_STREAM / TH_HTML_NO_POINTER */
    bool crt;                       /* open with CRT view enabled */
    bool autoplay;                  /* start playback automatically */
    bool loop;                      /* loop playback at end/start */
    bool agent_harness;             /* data-agent-harness="yes"|"no" */
    bool mouse_reporting;           /* data-mouse-reporting="on"|"off" */
    const char *crt_profile;        /* optional CRT profile id, or NULL */
    const char *crt_params_json;    /* optional JSON object of CRT overrides, or NULL */
    const char *control_visibility; /* optional: "always", "button", "on-complete", "hidden", or NULL */
    const char *presentation_json;  /* optional JSON presentation timeline, or NULL */
    const char *aspect_ratio;       /* optional: "4:3" (default), "16:9", "fit-browser", or NULL */
    bool no_filter;                 /* true to omit the embedded log filter from the exported page */
} th_html_export_opts;

/* As th_play_export_html, to an open file, which stays open. progress,
 * when not null, is called with ctx and how much is done, 0 to 99 percent,
 * each call higher than the last: reading a busy terminal's lines and
 * compressing them can take many seconds. */
typedef void (*th_progress_fn)(void *ctx, unsigned percent);
th_status th_play_export_html_fd(th_play *p, th_reader *archive, int fd, const char *title,
                                 const uint8_t *theme, uint64_t from_ns, uint64_t to_ns, int level, bool crt,
                                 uint16_t cols, th_progress_fn progress, void *ctx);
th_status th_play_export_html_views_fd(th_play *p, th_reader *archive, int fd, const char *title,
                                       const uint8_t *theme, uint64_t from_ns, uint64_t to_ns, int level,
                                       const th_html_export_opts *opts, uint32_t views, th_progress_fn progress, void *ctx);
/* Append chapters in order, starting at zero. Keep count and player options fixed.
 * The caller owns fd and all pointers. Each borrow ends when the call returns. */
th_status th_play_export_chapter_fd(th_play *p, th_reader *archive, int fd, const char *title,
    const uint8_t *theme, uint64_t from_ns, uint64_t to_ns, int level, const th_html_export_opts *opts,
    uint32_t views, th_progress_fn progress, void *ctx, size_t index, size_t count, const char *name);
th_status th_play_export_html_opts_fd(th_play *p, th_reader *archive, int fd, const char *title,
                                      const uint8_t *theme, uint64_t from_ns, uint64_t to_ns, int level,
                                      const th_html_export_opts *opts, th_progress_fn progress, void *ctx);
/* Puts the screen of the last seek into `out`, for code that draws a
 * th_state. Its title is the recording's extra bytes. A second call with
 * the same `out` writes only the cells that changed. */
th_status th_play_fill_state(th_play *p, th_state *out);
th_status th_play_fill_view(th_play *p, th_state *out, uint32_t rows, uint32_t cols);
/* Reopens the file when it has grown, or calls io again. */
th_status th_play_refresh(th_play *p);
/* Positive rows show older terminal output. Fixed screens ignore wheel input. */
th_status th_play_wheel(th_play *p, uint16_t row, uint16_t col, int32_t rows_up, bool *changed);
/* Terminal history rows and distance from the selected frame. Both
 * values are zero while the application owns the mouse. */
th_status th_play_scrollbar(const th_play *p, uint64_t *count, uint64_t *up);
/* Spatially derived scrollback over the active application's history. */
th_status th_play_scrollback_at(th_play *p, uint64_t at_ns); /* zero selects the tail */
th_status th_play_scrollback_count(th_play *p, uint64_t *rows_out);
th_status th_play_scrollback_size(th_play *p, uint32_t rows, uint32_t cols, uint64_t *count);
/* After count or view, true for primary terminal history starting at row zero
 * with mouse reporting off. False before the first successful selection. */
bool th_play_scrollback_terminal(const th_play *p);
th_status th_play_scrollback_view(th_play *p, uint64_t scroll_up, uint32_t rows, uint32_t cols, th_state *out);

/* A shim owns this handle through finish. append borrows the range only
 * for the call and ctx outlives the handle. Zero output bytes mean resize.
 * Poll returns ms until a pending publication, -1 for idle or -2 on failure.
 * The receiver owns its spool and decoder until rx_close. Callbacks borrow
 * their bytes for the call only and return zero on successful delivery. */
typedef struct th_capture th_capture;
th_capture *th_capture_new(uint16_t rows, uint16_t cols, uint64_t origin, void *ctx,
                           int (*append)(void *, const void *, size_t));
int th_capture_poll(th_capture *c);
void th_capture_output(th_capture *c, const void *data, size_t len, uint16_t rows, uint16_t cols);
bool th_capture_finish(th_capture *c);
typedef struct th_capture_rx th_capture_rx;
void th_capture_replies(th_capture *c, int (*reply)(void *, const void *, size_t), void *ctx);
bool th_capture_receive(th_capture_rx **slot, const char *root, const void *data, size_t len,
                        void *ctx, int (*output)(void *, const void *, size_t));
/* Borrow the receiver at the relay's batched ACK boundary. False withholds
 * the ACK for an incomplete fragment or a failed disk checkpoint. */
bool th_capture_rx_checkpoint(th_capture_rx *rx);
bool th_capture_rx_close(th_capture_rx **slot);

#ifdef __cplusplus
}
#endif
#endif /* TH_REC_H */
