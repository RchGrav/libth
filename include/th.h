/* Run events and terminal state. Recording and playback are in th_rec.h. */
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
    TH_ERR_EOF             = -8,
    TH_ERR_CANCELLED       = -9
} th_status;

typedef enum { TH_TRANSPORT_PIPE = 0, TH_TRANSPORT_PTY = 1 } th_transport;
typedef enum {
    TH_EXIT_RUNNING   = 0,
    TH_EXIT_EXITED    = 1,
    TH_EXIT_SIGNALLED = 2,
    TH_EXIT_UNKNOWN   = 3
} th_exit_kind;

typedef enum {
    TH_COLOR_DEFAULT = 0,
    TH_COLOR_INDEXED = 1,
    TH_COLOR_RGB     = 2
} th_color_kind;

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
 * erased cell, as the writer records it. A row marked spatial puts
 * the blanks it already holds in that form. */
th_status th_state_set_cell(th_state *s, uint8_t buf, uint32_t row, uint32_t col, const th_cell *cell);
th_status th_state_set_row_meta(th_state *s, uint8_t buf, uint32_t row, const th_row_meta *meta);
th_status th_state_set_cursor(th_state *s, uint8_t buf, const th_cursor *cursor);
th_status th_state_set_active_buffer(th_state *s, uint8_t buf);
th_status th_state_set_title(th_state *s, const char *title, size_t len);
/* Both buffers take the new size: what falls outside is dropped. */
th_status th_state_resize(th_state *s, uint32_t cols, uint32_t rows);

/* --- the writer --- */

/* Format 6 run metadata only. Borrows io.ctx until th_writer_close. */
th_status th_runs_open(th_writer **out, const th_io *io);
/* Resume an unfinished lifetime after reopening its relay position. */
th_status th_runs_resume(th_writer *w);
th_status th_begin_run(th_writer *w, uint64_t time_ns, th_transport transport,
                       const char *term_model, size_t term_model_len, uint64_t *run_id_out /* may be null */);
th_status th_end_run(th_writer *w, uint64_t time_ns, th_exit_kind exit_kind, int32_t exit_value);
th_status th_commit(th_writer *w);
th_status th_writer_close(th_writer *w);
th_status th_writer_open_calls(th_writer **out, const th_io *io);
typedef struct th_calls th_calls;
th_status th_calls_open(th_calls **out);
th_status th_calls_apply(th_calls *c, th_writer *w, const uint8_t *bytes, size_t len, size_t *used_out);
void th_calls_close(th_calls *c);

th_status th_reader_open(th_reader **out, const th_io *io);
/* Looks again for what a writer in another process has committed since. */
th_status th_reader_refresh(th_reader *r);
th_status th_reader_committed_end(const th_reader *r, uint64_t *offset_out);
void      th_reader_close(th_reader *r);

/* When the first run began, and the moment up to which the archive is whole. */
th_status th_reader_time_range(const th_reader *r, uint64_t *first_ns_out, uint64_t *through_ns_out);
/* Number of runs in the current commit. */
bool th_reader_running(const th_reader *r);
th_status th_reader_run_count(const th_reader *r, uint64_t *count_out);
/* The committed time range for one numbered run. Run numbering starts at one. */
th_status th_reader_run_range(const th_reader *r, uint64_t run, uint64_t *first_ns_out, uint64_t *through_ns_out);

/* Independently encode or decode one broker output block. */
int th_compress_output(const char *src, size_t len, char *dst, size_t cap, size_t *written);
int th_decompress_output(const char *src, size_t len, char *dst, size_t cap, size_t *written);

#ifdef __cplusplus
}
#endif
#endif /* TH_H */
