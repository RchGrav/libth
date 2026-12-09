//! Runs the Agent Mode web player unit tests (`web/check_agent.js`) under Node.

use std::path::Path;
use std::process::Command;

#[test]
fn agent_player_js_checks_pass() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("agent_player_js_checks_pass: skipped (node not found)");
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out = Command::new("node")
        .arg(root.join("web/check_agent.js"))
        .output()
        .expect("run node web/check_agent.js");
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    print!("{}", String::from_utf8_lossy(&out.stdout));
}
