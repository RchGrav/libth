/* The C interface of format 5, called from C: record, crash, recover,
 * play, export. tests/ffi_rec.rs compiles and runs this file. */
#include <stdio.h>
#include <string.h>
#include "th_rec.h"

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "failed: %s (line %d)\n", #x, __LINE__); return 1; } } while (0)
#define BEAT 62500000ull

static th_rec_cell cell(const char *text, uint32_t fg) {
    th_rec_cell c = {(const uint8_t *)text, strlen(text), fg, 0, TH_REC_ATTR_WIDTH(1), 0, 0};
    return c;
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
    th_rec_cell wide = cell("\xe4\xb8\x96", TH_REC_COLOR_RGB(0x3366ff));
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
    CHECK(th_state_get_cell(state, 0, 5, 0, &sc) == TH_OK && sc.width == 2 && sc.style.fg.value == 0x3366ff);
    CHECK(th_state_get_cell(state, 0, 5, 1, &sc) == TH_OK && sc.role == TH_ROLE_CONTINUATION);
    CHECK(th_state_get_cursor(state, 0, &cur) == TH_OK && cur.row == 5 && cur.column == 2);
    CHECK(th_play_seek(p, 1000 + 10 * BEAT, false) == TH_OK && th_play_fill_state(p, state) == TH_OK);
    CHECK(th_state_get_cell(state, 0, 2, 10, &sc) == TH_OK && sc.utf8_len == 1 && sc.utf8[0] == 'h');
    CHECK(th_state_get_cell(state, 0, 1, 10, &sc) == TH_OK && sc.role == TH_ROLE_EMPTY);
    th_state_destroy(state);
    CHECK(th_play_refresh(p) == TH_OK && th_play_seek(p, end, false) == TH_OK);
    CHECK(th_play_export_html(p, NULL, page, "from C", NULL, 0, 0, 19) == TH_OK);
    th_play_close(p);
    puts("ok");
    return 0;
}
