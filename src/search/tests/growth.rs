use super::*;

#[test]
fn growth_inside_a_window_keeps_each_existing_row_once() {
    let (path, mut file) = archive("growing", 4, 20, 9 * B);
    row(&mut file, B, 0, "first");
    row(&mut file, 3 * B, 1, "second");
    row(&mut file, 6 * B, 2, "third");
    file.finish(9 * B).unwrap();
    let mut scope = Scope {
        start: B,
        end: 4 * B + B / 2,
        center: B,
        row: -1,
        col: -1,
    };
    let mut search = Search::open(&path, scope).unwrap();
    assert_eq!(wait(&mut search, "", Action::First, 1).info.count, 2);
    scope.end = 8 * B;
    search.source(scope).unwrap();
    let page = wait(&mut search, "", Action::First, 2);
    assert_eq!(page.info.count, 3);
    let lines: Vec<_> = page.rows.iter().map(|(_, s)| s.to_str().unwrap()).collect();
    assert_eq!(lines, ["first", "second", "third"]);
    cleanup(path);
}
