//! Automated integration test running the multi-phase Format 6 layout and
//! bidirectional scroll stress suite across both Rust and `web/reader.js` + `web/history.js`.

#[path = "../examples/v6_stress/grid.rs"]
mod grid;
#[path = "../examples/v6_stress/phases.rs"]
mod phases;
#[path = "../examples/v6_stress/verify.rs"]
mod verify;

use std::fs;
use std::process::Command;

use grid::DriveMode;
use phases::run_all_phases;
use th::rec::file::Recording;
use th::rec::save::FileRecorder;
use verify::verify_recording;

#[test]
fn format6_stress_all_layouts_and_js_parity() {
    let pid = std::process::id();
    let origin = 1_000_000_000u64;

    for (tag, mode) in [
        ("explicit", DriveMode::ExplicitMoves),
        ("atomic", DriveMode::AtomicRedraw),
    ] {
        let path = std::env::temp_dir().join(format!("th-rec6-stress-{tag}-{pid}.th5"));
        let mut fr = FileRecorder::create(&path, 24, 80, origin, 12).unwrap();
        let workload = run_all_phases(mode, Some(fr.recorder()), None).unwrap();
        fr.finish(workload.end_ns).unwrap();

        let rep = verify_recording(&path, &workload.expectations).unwrap();
        assert!(rep.total_beats >= 80, "{tag}: unexpected beat count");
        assert!(rep.file_bytes > 0 && rep.chunks_count >= 1, "{tag}: empty recording");
        assert!(rep.scroll_refs_total >= 90, "{tag}: missing scroll references");
        assert_eq!(rep.forward_mismatches, 0, "{tag}: forward frame mismatch");
        assert_eq!(rep.reverse_mismatches, 0, "{tag}: reverse frame mismatch");
        assert_eq!(rep.spread_tears, 0, "{tag}: sub-beat spread tear");
        assert!(
            rep.region_history_mismatches.is_empty(),
            "{tag}: region history mismatches: {:?}",
            rep.region_history_mismatches
        );
        assert_eq!(rep.region_isolation_mismatches, 0, "{tag}: region isolation mismatch");
        assert!(rep.all_clean(), "{tag}: report not clean");

        if tag == "atomic" && Command::new("node").arg("--version").output().is_ok() {
            let mut rec = Recording::open(&path).unwrap();
            let first_start = rec.chunks()[0].start_ns;
            let chunk = rec.record(first_start).unwrap();
            let chunk_path = path.with_extension("chunk");
            let json_path = path.with_extension("json");
            fs::write(&chunk_path, chunk).unwrap();

            let mut json = String::from("[");
            for (idx, exp) in workload.expectations.iter().enumerate() {
                if idx > 0 {
                    json.push(',');
                }
                let sec = (exp.time_ns - first_start) as f64 / 1e9;
                json.push_str(&format!(
                    "{{\"label\":{:?},\"sec\":{sec:.9},\"rows\":{},\"cols\":{},\"regions\":[",
                    exp.label, exp.rows, exp.cols
                ));
                for (ri, (r, ev)) in exp.region_histories.iter().enumerate() {
                    if ri > 0 {
                        json.push(',');
                    }
                    let ev_json: Vec<String> = ev.iter().map(|s| format!("{:?}", s.trim_end())).collect();
                    json.push_str(&format!(
                        "{{\"top\":{},\"bottom\":{},\"left\":{},\"right\":{},\"evicted\":[{}]}}",
                        r.top,
                        r.bottom,
                        r.left,
                        r.right,
                        ev_json.join(",")
                    ));
                }
                json.push_str("]}");
            }
            json.push(']');
            fs::write(&json_path, json).unwrap();

            let status = Command::new("node")
                .arg("web/check_v6_stress.js")
                .arg(&chunk_path)
                .arg(&json_path)
                .status()
                .unwrap();
            let _ = fs::remove_file(&chunk_path);
            let _ = fs::remove_file(&json_path);
            assert!(status.success(), "web/check_v6_stress.js failed on atomic Format 6 chunk");
        }

        let _ = fs::remove_file(&path);
    }
}
