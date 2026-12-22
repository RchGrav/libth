/* The C interface of format 6, called from C: record, crash, recover,
 * play, export, spool mode, and play through calls. tests/ffi_rec.rs
 * compiles and runs this file. */
#include <stdio.h>
#include <string.h>
#include "th_rec.h"

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "failed: %s (line %d)\n", #x, __LINE__); return 1; } } while (0)
#define BEAT 62500000ull

static th_rec_cell cell(const char *text, uint32_t fg) {
    th_rec_cell c = {(const uint8_t *)text, strlen(text), fg, 0, TH_REC_ATTR_WIDTH(1), 0, 0};
    return c;
}

/* Reads a whole file into buf; its length, or -1. */
static long slurp(const char *path, uint8_t *buf, size_t cap) {
    FILE *f = fopen(path, "rb");
    if (!f) return -1;
    size_t n = fread(buf, 1, cap, f);
    fclose(f);
    return n < cap ? (long)n : -1;
}

static int spew(const char *path, const uint8_t *buf, size_t n) {
    FILE *f = fopen(path, "wb");
    if (!f) return -1;
    size_t w = fwrite(buf, 1, n, f);
    return fclose(f) == 0 && w == n ? 0 : -1;
}

/* The files of recording ctx, read through calls (th_play_io), as a
 * recording on another machine is. */
static FILE *open_part(const char *name, int file) {
    char path[1024];
    snprintf(path, sizeof(path), "%s%s", name, file == 1 ? ".closing" : file == 2 ? ".tail" : "");
    return fopen(path, "rb");
}

static int part_size(void *ctx, int file, uint64_t *size_out) {
    FILE *f = open_part(ctx, file);
    if (!f) return -1;
    long n = fseek(f, 0, SEEK_END) == 0 ? ftell(f) : -1;
    fclose(f);
    if (n < 0) return -1;
    *size_out = (uint64_t)n;
    return 0;
}

static int part_read(void *ctx, int file, uint64_t offset, void *data, size_t len) {
    FILE *f = open_part(ctx, file);
    if (!f) return -1;
    int ok = fseek(f, (long)offset, SEEK_SET) == 0 && fread(data, 1, len, f) == len;
    fclose(f);
    return ok ? 0 : -1;
}

/* A recording still being made, played through calls: a refresh shows
 * what was recorded since. */
static int through_calls(const char *file) {
    char live[1024];
    snprintf(live, sizeof(live), "%s.live", file);
    th_rec *r = NULL;
    th_play *p = NULL;
    th_rec_cell c, h = cell("h", 0), e = cell("e", 0);
    uint64_t origin, end;
    th_play_io io = {live, part_size, part_read}, none = {live, NULL, part_read};
    CHECK(th_play_open_io(&none, &p) == TH_ERR_INVALID_ARG);
    CHECK(th_rec_create(live, 24, 80, 1000, 3, &r) == TH_OK);
    CHECK(th_rec_write(r, 1000 + BEAT, 0, 0, &h, 1) == TH_OK && th_rec_flush(r) == TH_OK);
    CHECK(th_play_open_io(&io, &p) == TH_OK);
    CHECK(th_play_range(p, &origin, &end) == TH_OK && th_play_seek(p, end, false) == TH_OK);
    CHECK(th_play_get_cell(p, 0, 0, &c) == TH_OK && c.text_len == 1 && c.text[0] == 'h');
    CHECK(th_rec_write(r, 1000 + 3 * BEAT, 0, 1, &e, 1) == TH_OK && th_rec_flush(r) == TH_OK);
    CHECK(th_play_refresh(p) == TH_OK && th_play_range(p, &origin, &end) == TH_OK && th_play_seek(p, end, false) == TH_OK);
    CHECK(th_play_get_cell(p, 0, 1, &c) == TH_OK && c.text_len == 1 && c.text[0] == 'e');
    uint64_t kept = 1, size = 0;
    CHECK(th_play_kept_end(p, &kept) == TH_OK && kept == 16); /* the header: no chunk has closed */
    th_play_close(p);
    CHECK(th_rec_finish(r, 1000 + 4 * BEAT) == TH_OK);
    CHECK(th_play_open_io(&io, &p) == TH_OK && th_play_kept_end(p, &kept) == TH_OK && part_size(live, 0, &size) == 0);
    CHECK(kept > 16 && kept < size); /* the chunk, but not the list a clean finish ends the file with */
    th_play_close(p);
    return 0;
}

/* Records a spool, as a remote machine would, and puts it together under
 * another name, as the machine that started it would. */
static int spool(const char *file) {
    char there[512], here[512], name[600];
    snprintf(there, sizeof(there), "%s.there", file);
    snprintf(here, sizeof(here), "%s.here", file);
    th_rec *r = NULL;
    CHECK(th_rec_create_spool(there, 24, 80, 1000, &r) == TH_OK);
    th_rec_cell hi[2] = {cell("h", 0), cell("i", 0)};
    CHECK(th_rec_write(r, 1000 + 3 * BEAT, 0, 0, hi, 2) == TH_OK);
    CHECK(th_rec_finish(r, 1000 + 50 * BEAT) == TH_OK);

    static uint8_t buf[1 << 16];
    long n = slurp(there, buf, sizeof(buf));
    CHECK(n == 16 && spew(here, buf, (size_t)n) == 0);
    th_rec_rx *rx = NULL;
    CHECK(th_rec_rx_open(here, 3, &rx) == TH_OK);
    snprintf(name, sizeof(name), "%s.chunk-0000000000000000-0", there);
    CHECK((n = slurp(name, buf, sizeof(buf))) > 0);
    CHECK(th_rec_rx_chunk(rx, buf, (size_t)n) == TH_OK);
    CHECK(th_rec_rx_chunk(rx, buf, (size_t)n) == TH_OK); /* sent again: no change */
    CHECK(th_rec_rx_chunk(rx, buf, 3) == TH_ERR_CORRUPT);
    snprintf(name, sizeof(name), "%s.end", there);
    uint64_t end = 0;
    CHECK(slurp(name, buf, sizeof(buf)) == 8);
    for (int i = 7; i >= 0; i--) end = end << 8 | buf[i];
    CHECK(end == 1000 + 50 * BEAT);
    CHECK(th_rec_rx_finish(rx, end) == TH_OK);

    th_play *p = NULL;
    uint64_t origin, last;
    th_rec_cell c;
    CHECK(th_play_open(here, &p) == TH_OK);
    CHECK(th_play_range(p, &origin, &last) == TH_OK && origin == 1000 && last == end);
    CHECK(th_play_seek(p, end, false) == TH_OK);
    CHECK(th_play_get_cell(p, 0, 1, &c) == TH_OK && c.text_len == 1 && c.text[0] == 'i');
    th_play_close(p);
    return 0;
}

int main(int argc, char **argv) {
    CHECK(argc == 3);
    const char *file = argv[1], *page = argv[2];
    th_rec *r = NULL;
    CHECK(th_rec_create(NULL, 24, 80, 0, 3, &r) == TH_ERR_INVALID_ARG);
    CHECK(th_rec_create(file, 24, 80, 1000, 3, &r) == TH_OK);
    th_rec_cell hello[5] = {cell("h", 0), cell("e", 0), cell("l", 0), cell("l", 0), cell("o", TH_REC_COLOR_INDEXED(2))};
    CHECK(th_rec_write(r, 1000 + 3 * BEAT, 2, 10, hello, 5) == TH_OK);
    CHECK(th_rec_write(r, 1000, 24, 0, hello, 5) == TH_ERR_INVALID_ARG);
    CHECK(th_rec_scroll(r, 1000 + 40 * BEAT, 0, 23, 1) == TH_OK);
    th_rec_cell wide = cell("\xe4\xb8\x96", th_rec_palette(0x33, 0x66, 0xff));
    const uint32_t blue = wide.fg;
    wide.attr = TH_REC_ATTR_WIDTH(2);
    CHECK(th_rec_write(r, 1000 + 300 * BEAT, 5, 0, &wide, 1) == TH_OK);
    CHECK(th_rec_cursor(r, 1000 + 300 * BEAT, 5, 2) == TH_OK);
    CHECK(th_rec_flush(r) == TH_OK);
    th_rec_abort(r); /* as a crash would leave it */

    int recovered = 0;
    CHECK(th_rec_recover(file, 3, &recovered) == TH_OK && recovered == 1);
    CHECK(th_rec_recover(file, 3, &recovered) == TH_OK && recovered == 0);

    th_play *p = NULL;
    uint64_t origin, end;
    CHECK(th_play_open(file, &p) == TH_OK);
    CHECK(th_play_range(p, &origin, &end) == TH_OK && origin == 1000 && end == 1000 + 301 * BEAT);
    th_play_screen s;
    th_rec_cell c;
    CHECK(th_play_get_screen(p, &s) == TH_ERR_NOT_FOUND);
    CHECK(th_play_seek(p, 1000 + 10 * BEAT, false) == TH_OK);
    CHECK(th_play_get_screen(p, &s) == TH_OK && s.rows == 24 && s.cols == 80);
    CHECK(th_play_get_cell(p, 2, 14, &c) == TH_OK && c.text_len == 1 && c.text[0] == 'o' && c.fg == TH_REC_COLOR_INDEXED(2));
    CHECK(th_play_seek(p, end, false) == TH_OK); /* after the scroll, the text is one row up */
    CHECK(th_play_get_cell(p, 1, 10, &c) == TH_OK && c.text_len == 1 && c.text[0] == 'h');
    CHECK(th_play_get_cell(p, 5, 0, &c) == TH_OK && c.text_len == 3 && c.attr == TH_REC_ATTR_WIDTH(2));
    CHECK(th_play_get_screen(p, &s) == TH_OK && s.cursor_row == 5 && s.cursor_col == 2);
    CHECK(th_play_get_cell(p, 24, 0, &c) == TH_ERR_INVALID_ARG);
    /* The same screen as a th_state, for code that draws one. */
    th_state *state = NULL;
    th_cell sc;
    th_cursor cur;
    CHECK(th_state_create(&state, 1, 1) == TH_OK);
    CHECK(th_play_fill_state(p, state) == TH_OK);
    CHECK(th_state_get_cell(state, 0, 1, 10, &sc) == TH_OK && sc.utf8_len == 1 && sc.utf8[0] == 'h');
    CHECK(th_state_get_cell(state, 0, 5, 0, &sc) == TH_OK && sc.width == 2 &&
          sc.style.fg.kind == TH_COLOR_INDEXED && sc.style.fg.value == blue - 1);
    CHECK(th_state_get_cell(state, 0, 5, 1, &sc) == TH_OK && sc.role == TH_ROLE_CONTINUATION);
    CHECK(th_state_get_cursor(state, 0, &cur) == TH_OK && cur.row == 5 && cur.column == 2);
    CHECK(th_play_seek(p, 1000 + 10 * BEAT, false) == TH_OK && th_play_fill_state(p, state) == TH_OK);
    CHECK(th_state_get_cell(state, 0, 2, 10, &sc) == TH_OK && sc.utf8_len == 1 && sc.utf8[0] == 'h');
    CHECK(th_state_get_cell(state, 0, 1, 10, &sc) == TH_OK && sc.role == TH_ROLE_EMPTY);
    th_state_destroy(state);
    CHECK(th_play_refresh(p) == TH_OK && th_play_seek(p, end, false) == TH_OK);
    CHECK(th_play_export_html(p, NULL, page, "from C", NULL, 0, 0, 19, false, 0) == TH_OK);
    CHECK(th_play_export_html(p, NULL, page, "from C", NULL, 0, 0, 19, true, 80) == TH_OK);
    th_play_close(p);
    if (spool(file) != 0 || through_calls(file) != 0) return 1;
    puts("ok");
    return 0;
}
