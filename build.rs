// Keep independent Zstandard frames so exports can omit optional code without
// decompressing it. Only these build inputs become executable browser code.
#[cfg(feature = "player")]
use std::{env, fs, path::PathBuf};

#[cfg(feature = "player")]
fn bundle(name: &str, sources: &[&str]) {
    let mut js = String::new();
    for source in sources {
        let path = format!("web/{source}.js");
        println!("cargo:rerun-if-changed={path}");
        js.push_str(&fs::read_to_string(path).unwrap());
        js.push('\n');
        if *source == "search_worker" {
            js.push_str("/* end worker */\n");
        }
    }
    let style = match name {
        "core" => Some("web/controls.css"),
        "buttons" => Some("web/buttons.css"),
        "crt" => Some("web/housing.css"),
        "lcd" => Some("web/lcd.css"),
        _ => None,
    };
    if let Some(path) = style {
        println!("cargo:rerun-if-changed={path}");
        let css = fs::read_to_string(path).unwrap();
        js.push_str(&format!(
            "document.currentScript.parentElement.querySelector('style').textContent+={css:?};\n"
        ));
    }
    let mut buf = Vec::with_capacity(zstd_safe::compress_bound(js.len()));
    zstd_safe::compress(&mut buf, js.as_bytes(), 18).unwrap();
    fs::write(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(name), buf).unwrap();
}

fn main() {
    #[cfg(feature = "player")]
    {
        bundle("reader", &["mouse", "chunk", "reader", "pinot_reader", "history"]);
        bundle("filter", &["search_worker", "search"]);
        bundle(
            "core",
            &["jog", "shapes", "timeline", "orchestrator", "lens", "controls", "player_crt"],
        );
        bundle("live", &["mouse_link", "stream", "live"]);
        bundle("pointer", &["trajectory", "pointer"]);
        bundle("crt", &["crt_profiles", "crt", "monitor", "monitor_svg"]);
        for name in ["buttons", "classic", "studio", "wide", "lcd"] {
            bundle(name, &[name]);
        }
        bundle("player", &["canvas_draw", "player"]);
    }
}
