// The browser's recording decoder also reads the compressed player modules.
// Never splice recording data, presentation JSON or user strings into code.
use super::html::base64;
use super::html::HtmlOptions;
use crate::{Error, Result};
use std::io::Write;

pub const TERMINAL: u32 = 1;
pub const CLASSIC: u32 = 2;
pub const STUDIO: u32 = 4;
pub const WIDE: u32 = 8;
pub const LCD: u32 = 16;
pub const ALL: u32 = TERMINAL | CLASSIC | STUDIO | WIDE | LCD;

/// Parse the same display selection in both command-line exporters.
pub fn parse_views(list: &str) -> Option<u32> {
    if list == "all" {
        return Some(ALL);
    }
    list.split(',').try_fold(0, |mask, name| {
        let bit = match name {
            "terminal" => TERMINAL,
            "classic" => CLASSIC,
            "studio" => STUDIO,
            "wide" => WIDE,
            "lcd" => LCD,
            _ => return None,
        };
        Some(mask | bit)
    })
}

pub fn views(opts: &HtmlOptions) -> Result<u32> {
    match opts.views {
        0 if matches!(opts.aspect_ratio.as_deref(), Some("16:9" | "16x9")) => Ok(TERMINAL | WIDE),
        0 => Ok(TERMINAL | CLASSIC),
        n if n & !ALL == 0 => Ok(n),
        _ => Err(Error::InvalidArg),
    }
}

macro_rules! asset {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name)).as_slice()
    };
}

fn write_packed_frames(out: &mut dyn Write, frames: &[&[u8]]) -> Result<()> {
    // fzstd accepts consecutive frames. The second script gets a private scope
    // even when two independent recording sections share a document.
    let inflate = include_str!("../../web/fzstd.js");
    write!(
        out,
        "<!-- On th:ready, event.detail is the player. Try player.setScene({{view:'lcd'}}) if getViews() includes lcd.
Use getViews(), getChapters(), goToChapter(0), seek(seconds), play(), pause(), orchestrate(spec).
Listen for th:chapter and th:control on the section. Cancel th:control to replace its action. -->
<script>\n(()=>{{function decoder(self,module,define){{\n{inflate}\nreturn self.fzstd}}\nconst packed='"
    )
    .map_err(|_| Error::Io)?;
    base64(out, &frames.concat()).map_err(|_| Error::Io)?;
    out.write_all(
        br#"';
const here=document.currentScript, run=document.createElement('script');
run.nonce=here.nonce;
run.textContent='((globalThis,module,define)=>{const fzstd=('+decoder+')({});\n'+
 new TextDecoder().decode(decoder({}).decompress(Uint8Array.from(atob(packed),c=>c.charCodeAt(0))))+'\n})({})';
here.parentNode.append(run);
run.remove();
})();
</script>
</section>
"#,
    )
    .map_err(|_| Error::Io)
}

/// Emit the flat live terminal player bundle (available in both `PLAYER=1` and `PLAYER=0`).
pub(crate) fn write_live_scripts(out: &mut dyn Write, include_crt_views: bool) -> Result<()> {
    let mut frames = vec![asset!("reader"), asset!("filter"), asset!("live")];
    #[cfg(feature = "player")]
    frames.push(asset!("pointer"));
    frames.push(asset!("core"));
    #[cfg(feature = "player")]
    if include_crt_views {
        frames.extend_from_slice(&[
            asset!("buttons"),
            asset!("lcd"),
            asset!("crt"),
            asset!("classic"),
            asset!("studio"),
            asset!("wide"),
        ]);
    }
    #[cfg(not(feature = "player"))]
    let _ = include_crt_views;
    frames.push(asset!("player"));
    write_packed_frames(out, &frames)
}

#[cfg(not(feature = "player"))]
pub fn write_scripts(_out: &mut dyn Write, _opts: &HtmlOptions) -> Result<()> {
    Err(Error::Unsupported)
}

#[cfg(feature = "player")]
pub fn write_scripts(out: &mut dyn Write, opts: &HtmlOptions) -> Result<()> {
    let mask = views(opts)?;
    let mut frames = vec![asset!("reader")];
    if opts.embed_filter {
        frames.push(asset!("filter"));
    }
    if opts.controls & super::html::HTML_STREAM != 0 {
        frames.push(asset!("live"));
    }
    if opts.controls & super::html::HTML_NO_POINTER == 0 {
        frames.push(asset!("pointer"));
    }
    frames.push(asset!("core"));
    if mask != TERMINAL {
        frames.push(asset!("buttons"));
    }
    if mask & LCD != 0 {
        frames.push(asset!("lcd"));
    }
    if mask & (CLASSIC | STUDIO | WIDE) != 0 {
        frames.push(asset!("crt"));
        for (flag, src) in [
            (CLASSIC, asset!("classic")),
            (STUDIO, asset!("studio")),
            (WIDE, asset!("wide")),
        ] {
            if mask & flag != 0 {
                frames.push(src);
            }
        }
    }
    frames.push(asset!("player"));
    write_packed_frames(out, &frames)
}
