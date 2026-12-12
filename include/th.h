/* th.h - the C interface to libth, the terminal history library.
 *
 * crates/libth/SPEC.md section 17 is the contract. This header declares the
 * part of it that is built (src/ffi.rs, src/ffi_lines.rs): a state and its
 * setters, the writer of screens and of logical lines, themes and
 * hyperlinks, the reader that seeks to a moment, the line readers, and the
 * reflowed viewport. It declares nothing that does nothing.
 *
 * Named in section 17 and not here yet, because the code behind them is not
 * written: the spool, caller-supplied transactions, single-event stepping,
 * live-writer reads, and exports.
 *
 * Differences from section 17, each with its reason in src/ffi.rs:
 * - th_state_set_* exist (amendment A5.1: without them a C host cannot build
 *   a state).
 * - th_diff_states takes a null `before`, meaning the writer's own screen.
 * - th_reader_time_range says what moments an archive covers.
 * - th_reader_line_range says which lines an archive holds, and
 *   th_line_rows where a line's rows start at a width: a scrollback that
 *   reflows needs both to scroll a row at a time.
 * - th_layout_viewport with anchor line 0 puts the newest line at the
 *   bottom, as a console shows its end.
 * - th_seek_time in a logical span reports TH_REPR_LOGICAL. The caller uses
 *   th_layout_viewport to lay out the lines at its own size.
 * - th_writer_cfg holds only what is used; th_reader_open takes no config.
 *
 * Every pointer is null or valid. A null where one is needed returns
 * TH_ERR_INVALID_ARG. Times are nanoseconds and never go back. */
#ifndef TH_H
#define TH_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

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

/* Where the host keeps the archive. Each returns 0, or nonzero for failure.
 * append writes at the end and says where the bytes begin. read_at fills
 * all of `len` or fails. truncate may be null; it is used once, when a
 * writer reopens an archive after a crash. */
typedef struct {
    void *ctx;
    int (*append)(void *ctx, const void *data, size_t len, uint64_t *offset_out);
    int (*read_at)(void *ctx, uint64_t offset, void *data, size_t len);
    int (*truncate)(void *ctx, uint64_t new_size);
    int (*size)(void *ctx, uint64_t *size_out);
    int (*flush)(void *ctx);
    int (*sync)(void *ctx);
} th_io;

typedef struct {
    uint8_t  kind;  /* th_color_kind */
    uint32_t value; /* 0, 0..255, or 0x00RRGGBB */
} th_color;

#define TH_FLAG_BOLD      1U
#define TH_FLAG_FAINT     2U
#define TH_FLAG_ITALIC    4U
#define TH_FLAG_BLINK     8U
#define TH_FLAG_REVERSE   16U
#define TH_FLAG_CONCEAL   32U
#define TH_FLAG_STRIKE    64U
#define TH_FLAG_OVERLINE  128U

typedef struct {
    uint32_t flags;        /* TH_FLAG_* */
    uint8_t  underline;    /* 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed */
    th_color fg;
    th_color bg;
    th_color underline_color;
    uint32_t hyperlink_id; /* 0 = none */
} th_style;

#define TH_ROLE_EMPTY        0
#define TH_ROLE_LEADING      1
#define TH_ROLE_CONTINUATION 2

/* An empty cell has width 1 and no text. A leading cell has width 1 or 2
 * and the text of one grapheme. A continuation, the second half of a wide
 * glyph, has width 0 and no text. */
typedef struct {
    uint8_t     role;       /* TH_ROLE_* */
    uint8_t     width;
    uint8_t     meaningful; /* 0 for padding never written or erased */
    th_style    style;
    const char *utf8;
    uint16_t    utf8_len;
} th_cell;

typedef enum {
    TH_ROW_OPEN      = 0,
    TH_ROW_HARD_LF   = 1,
    TH_ROW_SOFT_WRAP = 2,
    TH_ROW_SPATIAL   = 3
} th_row_ending;

/* A host recording a screen marks every row TH_ROW_SPATIAL and leaves the
 * rest zero: on such a row an erased cell and a plain space are one value. */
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
    uint8_t session_id[16]; /* names a new archive; an existing one keeps its own */
    int     zstd_level;     /* 0 = the library's default (3); 1..22 */
} th_writer_cfg;

typedef struct th_writer th_writer;
typedef struct th_reader th_reader;
typedef struct th_state  th_state;

/* --- the state: one screen, both buffers (0 primary, 1 alternate) --- */

th_status th_state_create(th_state **out, uint32_t cols, uint32_t rows);
void      th_state_destroy(th_state *s);
th_status th_state_clone(const th_state *src, th_state **out);
th_status th_state_get_dims(const th_state *s, uint32_t *cols_out, uint32_t *rows_out);
th_status th_state_get_active_buffer(const th_state *s, uint8_t *buf_out);
th_status th_state_get_cursor(const th_state *s, uint8_t buf, th_cursor *out);
/* out->utf8 is borrowed: good until the next call on the same state. */
th_status th_state_get_cell(const th_state *s, uint8_t buf, uint32_t row, uint32_t col, th_cell *out);

th_status th_state_get_row_meta(const th_state *s, uint8_t buf, uint32_t row, th_row_meta *out);

/* On a TH_ROW_SPATIAL row a blank (an empty cell, or a plain space, with no
 * visible style but perhaps a background) is kept in its normal form, the
 * erased cell (§5.7), as the writer records it. A row marked spatial puts
 * the blanks it already holds in that form. */
th_status th_state_set_cell(th_state *s, uint8_t buf, uint32_t row, uint32_t col, const th_cell *cell);
th_status th_state_set_row_meta(th_state *s, uint8_t buf, uint32_t row, const th_row_meta *meta);
th_status th_state_set_cursor(th_state *s, uint8_t buf, const th_cursor *cursor);
th_status th_state_set_active_buffer(th_state *s, uint8_t buf);
th_status th_state_set_title(th_state *s, const char *title, size_t len);
/* Both buffers take the new size: what falls outside is dropped. */
th_status th_state_resize(th_state *s, uint32_t cols, uint32_t rows);

/* --- the writer --- */

th_status th_writer_open(th_writer **out, const th_io *io, const th_writer_cfg *cfg /* may be null */);
/* Set the checkpoint interval to 1, 2, 4, 8, or 16 seconds before opening a
 * span. A checkpoint comes sooner once the journals since the last one take
 * 32 times its capture's bytes (SPEC.md A13). */
th_status th_set_keyframe_seconds(th_writer *w, uint32_t seconds);
th_status th_begin_run(th_writer *w, uint64_t time_ns, th_transport transport,
                       const char *term_model, size_t term_model_len, uint64_t *run_id_out /* may be null */);
th_status th_begin_spatial_span(th_writer *w, uint64_t time_ns,
                                const th_state *initial, uint64_t *span_id_out /* may be null */);

/* Records what differs between `before` and `after` as one transaction, and
 * nothing when nothing differs. A null `before` is the screen the writer has.
 * The transaction begins with a scroll when motion search finds rows drawn
 * again a few rows higher or lower and the scroll saves cells (SPEC.md A15). */
th_status th_diff_states(const th_state *before, const th_state *after,
                         uint8_t event_kind, th_writer *w, uint64_t time_ns);
/* As th_diff_states from the writer's screen, when the terminal emulator
 * moved `count` rows from row `source` to row `dest`: that move is weighed
 * with the one motion search finds, and the rows it moved may have changed
 * since (SPEC.md A15). */
th_status th_record_scroll(th_writer *w, const th_state *after, uint64_t time_ns,
                           uint32_t source, uint32_t destination, uint32_t count);
/* Tells the writer the time. Call it while the screen is still, too: a
 * second is written when time has passed it, not when a change arrives. */
th_status th_advance_time(th_writer *w, uint64_t time_ns);
/* Publishes elapsed time when the span is idle, without a keyframe. */
th_status th_publish_idle_time(th_writer *w, uint64_t time_ns);

th_status th_end_span(th_writer *w, uint64_t time_ns);
th_status th_end_run(th_writer *w, uint64_t time_ns, th_exit_kind exit_kind, int32_t exit_value);

th_status th_commit(th_writer *w);
th_status th_sync(th_writer *w);
/* Commits and frees the writer. End the span and the run first. */
th_status th_writer_close(th_writer *w);

/* --- a call log (SPEC.md A22) --- */

/* A writer that writes no archive: each call made to it becomes one frame,
 * appended through `io`, which needs only append and flush. It takes
 * th_begin_run, th_end_run, th_begin_spatial_span, th_begin_logical_span,
 * th_end_span, th_advance_time, th_publish_idle_time, th_commit,
 * th_register_theme, th_register_hyperlink, th_begin_line, th_edit_line,
 * th_keep_line, th_end_line and th_writer_close (which logs a commit). Every
 * other call that takes a writer gives TH_ERR_UNSUPPORTED. The ids it gives
 * back are its own. */
th_status th_writer_open_calls(th_writer **out, const th_io *io);

/* Makes a call log's calls on a writer, in order. th_calls_apply takes the
 * whole frames at the start of `bytes` and sets *used_out to the bytes they
 * take; a frame cut short waits for a later call with the rest of it. Keep
 * one th_calls for one log: it maps the log's ids to the writer's. A frame
 * that the writer refuses stops the replay with the writer's status. */
typedef struct th_calls th_calls;
th_status th_calls_open(th_calls **out);
th_status th_calls_apply(th_calls *c, th_writer *w, const uint8_t *bytes, size_t len, size_t *used_out);
void th_calls_close(th_calls *c);

/* --- logical text (section 7) --- */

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
    const char *utf8;
    uint16_t    utf8_len;
    uint8_t     display_width; /* 0, 1 or 2 */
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

th_status th_register_theme(th_writer *w, const th_theme *theme, uint32_t *theme_id_out);
th_status th_register_hyperlink(th_writer *w, const th_hyperlink *link, uint32_t *hyperlink_id_out);
th_status th_begin_logical_span(th_writer *w, uint64_t time_ns, uint64_t *span_id_out /* may be null */);
th_status th_begin_line(th_writer *w, uint64_t time_ns, th_line_source source, uint64_t *line_id_out);
/* TH_ERR_NOT_FOUND for a line ended so long ago it is no longer held. */
th_status th_edit_line(th_writer *w, uint64_t time_ns, uint64_t line_id, const th_text_edit *edit);
th_status th_end_line(th_writer *w, uint64_t time_ns, uint64_t line_id, th_line_ending ending);
/* Two versions of a line at one moment are one, the second, unless the
 * host keeps the first: after th_keep_line, the line's next change makes a
 * new version even at the same moment. Call it before a change that
 * overwrites what the newest version shows (a spinner's next step in the
 * same read), so a player that plays every version shows each. */
th_status th_keep_line(th_writer *w, uint64_t line_id);
/* Writes the lines held without committing them; th_commit does both. */
th_status th_flush(th_writer *w);

/* --- the reader --- */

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

th_status th_reader_open(th_reader **out, const th_io *io);
/* Looks again for what a writer in another process has committed since. */
th_status th_reader_refresh(th_reader *r);
/* Writes a selected range as a standalone archive. Takes ownership of fd,
 * which must refer to an empty, seekable file. */
th_status th_reader_export_range(th_reader *r, int fd, uint64_t start_ns, uint64_t end_ns,
                                 void (*progress)(void *, uint64_t), void *context);

th_status th_reader_committed_end(const th_reader *r, uint64_t *offset_out);
void      th_reader_close(th_reader *r);

/* When the first run began, and the moment up to which the archive is whole. */
th_status th_reader_time_range(const th_reader *r, uint64_t *first_ns_out, uint64_t *through_ns_out);
/* Number of runs in the current commit. */
th_status th_reader_run_count(const th_reader *r, uint64_t *count_out);
/* The committed time range for one numbered run. Run numbering starts at one. */
th_status th_reader_run_range(const th_reader *r, uint64_t run, uint64_t *first_ns_out, uint64_t *through_ns_out);

/* The screen at target_ns. Recovery may return an earlier committed time.
 * out may be null. */
th_status th_seek_time(th_reader *r, uint64_t target_ns, th_seek_result *out);

typedef enum { TH_SEEK_JOURNAL = 0, TH_SEEK_BEAT = 1, TH_SEEK_ANCHOR = 2 } th_seek_tier;
/* Reconstruct the event, beat, or group start at the target time. */
th_status th_seek_time_tier(th_reader *r, uint64_t target_ns, th_seek_tier tier, th_seek_result *out);
/* Advance elapsed wall time at a signed rate, clamped to the recording. */
th_status th_advance_playhead(th_reader *r, uint64_t wall_delta_ns, double rate,
                             bool *defer_presentation_out, th_seek_result *out);
/* The screen the last seek landed on: the reader's own working screen, lent,
 * not copied (SPEC.md A16). Good until the next call that changes `r` (a
 * seek, a refresh, a layout or an export), or until `r` is closed. */
th_status th_get_state(const th_reader *r, const th_state **state_out);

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

/* The first and last line id the archive holds; TH_ERR_NOT_FOUND for none. */
th_status th_reader_line_range(const th_reader *r, uint64_t *first_out, uint64_t *last_out);
/* A line as it was at `at_time_ns` (TH_NO_TIME: its latest version). */
/* Borrow the current UTF-8 text until the next line read on this reader. */
th_status th_read_line_text(th_reader *r, uint64_t line_id, const char **text, size_t *len);
th_status th_get_line_version(th_reader *r, uint64_t line_id, uint64_t at_time_ns, th_line_info *info_out);
/* Glyphs of one version. Their text is borrowed: good until the next call on `r`. */
th_status th_read_line_glyphs(th_reader *r, uint64_t line_id, uint64_t version,
                              uint64_t start_glyph, size_t max_glyphs,
                              th_glyph *glyphs_out, size_t *count_out);
/* Where each row of a line starts at `width` columns. *count_out is the
 * number of rows; at most `max` starts are written. */
th_status th_line_rows(th_reader *r, uint64_t line_id, uint64_t at_time_ns, uint32_t width,
                       uint64_t *starts_out, size_t max, size_t *count_out);
/* Lines laid out at width x height, as at `at_time_ns`, into `viewport_out`
 * (replaced). Anchor line 0: the newest line ends on the bottom row.
 * Otherwise the row holding `anchor_glyph` of that line is the top row. */
th_status th_layout_viewport(th_reader *r, uint64_t anchor_line_id, uint64_t anchor_glyph,
                             uint32_t width, uint32_t height, uint64_t at_time_ns,
                             th_state *viewport_out);

/* Playing on the beat schedule (SPEC.md A19). Beats are 1/16 s and count
 * from the start of the run a moment falls in. A player shows each beat's
 * changes across the beat, in the order they were made.
 * th_reader_beat_time: the time a player shows at the playhead. Where a
 * switch between lines and a screen divides the playhead's beat, the side
 * the playhead is in shows all of the beat's changes across its own part
 * of the beat. Give the time to th_layout_played or th_play_seek.
 * th_layout_played: the lines at that time, laid out at width x height as
 * th_layout_viewport lays them out with anchor line 0. spread: the beat's
 * line versions are shown across the beat. With spread false, the
 * result includes the entire beat. */
th_status th_reader_beat_time(th_reader *r, uint64_t playhead_ns, uint64_t *time_out);
th_status th_layout_played(th_reader *r, uint32_t width, uint32_t height, uint64_t time_ns, bool spread,
                           th_state *viewport_out);

/* Logical playback anchored by line and glyph. The reported count excludes
 * the visible rows. Positive wheel deltas move toward earlier content. */
th_status th_layout_playback(th_reader *r, uint32_t width, uint32_t height, uint64_t time_ns, bool spread,
                             th_state *out, uint64_t *count, uint64_t *up);
th_status th_play_lines_wheel(th_reader *r, int32_t rows_up, bool *changed);

/* Independently encode or decode one broker output block. */
int th_compress_output(const char *src, size_t len, char *dst, size_t cap, size_t *written);
int th_decompress_output(const char *src, size_t len, char *dst, size_t cap, size_t *written);

#ifdef __cplusplus
}
#endif
#endif /* TH_H */
