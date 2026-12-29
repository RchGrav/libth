#pragma once
#include "th_rec.h"

/* A search owns a private reader for a local archive and its screen file.
 * Pass live handles and valid pointers. Only fd and close accept NULL.
 * Negative row selects the recording. Otherwise row and col select history. */
typedef struct th_search th_search;
typedef struct { uint64_t start, end, center; int32_t row, col; } th_scope;
typedef struct { uint64_t at, time, op, line; bool logical; } th_hit;
typedef struct {
    uint16_t bounds[4]; /* top, left, bottom, right */
    size_t count, selected, examples;
    uint64_t generation;
    bool done, failed;
} th_search_info;
th_search *th_search_open(const char *file, th_scope scope);
void th_search_close(th_search *s);
int th_search_fd(const th_search *s);
void th_search_source(th_search *s, th_scope scope);
/* Actions 0 update, +/-1 row, +/-2 page, +/-3 edge, 4 exclude, 5 undo,
 * 6 clear examples, 7 select line. The optional hit identifies a clicked row. */
void th_search_edit(th_search *s, const char *query, int action, const th_hit *hit, size_t height, uint64_t generation);
/* Read the latest page after fd becomes readable. Row text lasts until
 * the next page or close. NULL means the row lies outside the page. */
th_search_info th_search_page(th_search *s);
/* The current page reports rejected edits separately from archive errors. */
enum { TH_SEARCH_OK, TH_SEARCH_MISSING, TH_SEARCH_NO_TERMS, TH_SEARCH_LIMIT, TH_SEARCH_NO_EXAMPLES };
int th_search_issue(const th_search *s);
const char *th_search_row(const th_search *s, size_t index, th_hit *hit);
/* Sorted deduplicated matching frame timestamps (ns) across the whole scope
 * when the current query is non-empty; valid until the next th_search_page. */
size_t th_search_frames(const th_search *s, const uint64_t **out_times);
/* All matching occurrences in sorted order for the current page; valid until
 * the next th_search_page. */
size_t th_search_hits(const th_search *s, const th_hit **out_hits);
/* Resolve the selected plain log line near scope.center within the run.
 * Text and file are borrowed NUL-terminated strings. Only true sets hit. */
bool th_search_log_line(const char *file, th_scope scope, const char *text, th_hit *hit);
uint64_t th_search_time(th_reader *r, th_play *p, th_hit hit, uint64_t first, uint64_t last);
int th_search_frame(th_hit hit, th_reader *r, th_play *p, th_state *out, uint32_t width, uint32_t height);
