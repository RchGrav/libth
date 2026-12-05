//! The C interface of format 5 (`include/th_rec.h`), called from C. This
//! test compiles `tests/ffi_rec.c` against the static library and runs it.
#![cfg(unix)]

use std::path::Path;
use std::process::Command;

#[test]
fn a_c_host_records_recovers_plays_and_exports() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // The static library is built beside the test's own binary.
    let exe = std::env::current_exe().unwrap();
    let lib = exe.parent().unwrap().parent().unwrap().join("libth.a");
    if Command::new("cc").arg("--version").output().is_err() || !lib.exists() {
        println!("skipped: this check needs cc and {}", lib.display());
        return;
    }
    let dir = std::env::temp_dir().join(format!("th-ffi-rec-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("ffi_rec");
    let built = Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(root.join("include"))
        .arg(root.join("tests/ffi_rec.c"))
        .arg(&lib)
        .args(["-lpthread", "-ldl", "-lm", "-o"])
        .arg(&bin)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let (file, page) = (dir.join("c.th5"), dir.join("c.html"));
    let ran = Command::new(&bin).arg(&file).arg(&page).output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    let html = std::fs::read_to_string(&page).unwrap();
    assert!(html.contains("<title>from C</title>") && html.contains("data-th-chunk=\"0\""));
    let _ = std::fs::remove_dir_all(&dir);
}
