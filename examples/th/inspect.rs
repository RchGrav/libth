//! `th inspect`: engineering debugger and structural inspector for Format 5/6
//! (`.th5`) recordings. Reports chunk codecs (`Stored`, `Zstd`, `SeededDict`),
//! compression ratios, keyframe bitmaps, code-page glyph counts, and `ScrollIndex`
//! regional scroll statistics (`OP_SCROLL`, `\0BM6R` sub-rectangles, `\0BM6M` markers).

use std::path::PathBuf;

use th::rec::chunk::{Chunk, LeadIn};
use th::rec::file::Recording;

const FILE_HEADER_BYTES: usize = 16;

const USAGE: &str = "usage: th inspect [--json] [--verbose] <FILE.th5>

Inspects a Format 5/6 (.th5) recording's chunks, codecs, keyframes, and regional scrolls.
  --json      Emit machine-readable JSON diagnostics
  -v, --verbose  List every chunk and scroll event";

pub fn run(args: &[String]) -> Result<i32, String> {
    let mut json = false;
    let mut verbose = false;
    let mut file: Option<PathBuf> = None;

    for a in args {
        match a.as_str() {
            "-h" | "--help" => { println!("{USAGE}"); return Ok(0); }
            "--json" => json = true,
            "-v" | "--verbose" => verbose = true,
            s if s.starts_with('-') => return Err(format!("unknown flag '{s}'\n\n{USAGE}")),
            s if file.is_none() => file = Some(PathBuf::from(s)),
            _ => return Err(USAGE.into()),
        }
    }
    let path = file.ok_or(USAGE)?;
    let file_bytes = std::fs::read(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut rec = Recording::open(&path).map_err(|e| format!("open {}: {e:?}", path.display()))?;

    let origin_ns = rec.origin_ns();
    let end_ns = rec.end_ns().map_err(|e| format!("end_ns: {e:?}"))?;
    let duration_sec = end_ns.saturating_sub(origin_ns) as f64 / 1e9;
    let entries: Vec<_> = rec.chunks().to_vec();

    let mut total_raw = 0usize;
    let mut total_stored = 0usize;
    let mut codec_counts = [0usize; 4];
    let mut total_slices = 0usize;
    let mut total_full_kf = 0usize;
    let mut total_scroll_refs = 0usize;
    let mut bm6r_markers = 0usize;
    let mut bm6m_markers = 0usize;
    let mut op_scrolls = 0usize;
    let mut boundaries = 0usize;
    let mut chunk_rows = Vec::new();

    for e in &entries {
        let off = e.offset as usize;
        let on_disk_lead = if off + 32 <= file_bytes.len() {
            LeadIn::parse(&file_bytes[off..]).ok()
        } else {
            None
        };
        let disk_codec = on_disk_lead.map_or(0, |l| l.codec);
        let disk_stored = on_disk_lead.map_or(0, |l| l.data_len);
        codec_counts[usize::from(disk_codec).min(3)] += 1;

        let standalone = rec.record(e.start_ns).map_err(|er| format!("record {}: {er:?}", e.start_ns))?;
        let lead = LeadIn::parse(&standalone).map_err(|er| format!("lead {}: {er:?}", e.start_ns))?;
        let (chunk, _) = Chunk::parse(&standalone).map_err(|er| format!("chunk {}: {er:?}", e.start_ns))?;
        total_raw += lead.raw_len;
        total_stored += if disk_stored > 0 { disk_stored } else { lead.data_len };

        let slices = chunk.slices();
        let full_kf = lead.map.count_ones() as usize;
        total_slices += slices;
        total_full_kf += full_kf;

        let scrolls = chunk.scrolls();
        total_scroll_refs += scrolls.len();
        let mut c_bm6r = 0usize;
        let mut c_bm6m = 0usize;
        let mut c_op = 0usize;
        for sr in scrolls {
            if sr.k == 0 && sr.bottom == 65534 {
                c_bm6r += 1;
            } else if sr.k == 0 {
                boundaries += 1;
            } else if !sr.explicit && sr.move_index >= 0x8000_0000 {
                c_bm6m += 1;
            } else {
                c_op += 1;
            }
        }
        bm6r_markers += c_bm6r;
        bm6m_markers += c_bm6m;
        op_scrolls += c_op;

        chunk_rows.push((
            lead.version,
            (e.start_ns - origin_ns) as f64 / 1e9,
            disk_codec,
            lead.raw_len,
            if disk_stored > 0 { disk_stored } else { lead.data_len },
            slices,
            full_kf,
            lead.base,
            chunk.glyphs().len(),
            scrolls.len(),
            c_bm6r,
        ));
    }

    let ratio = if total_stored > 0 { total_raw as f64 / total_stored as f64 } else { 1.0 };

    if json {
        println!(
            "{{\"file_bytes\":{},\"origin_ns\":{origin_ns},\"end_ns\":{end_ns},\"duration_sec\":{duration_sec:.3},\
             \"chunks\":{},\"total_raw_bytes\":{total_raw},\"total_stored_bytes\":{total_stored},\"compression_ratio\":{ratio:.3},\
             \"codecs\":{{\"stored\":{},\"zstd\":{},\"seeded_dict\":{}}},\
             \"slices\":{total_slices},\"full_keyframes\":{total_full_kf},\"diff_keyframes\":{},\
             \"scroll_index\":{{\"total\":{total_scroll_refs},\"op_scroll\":{op_scrolls},\"bm6r_subrect\":{bm6r_markers},\"bm6m_inplace\":{bm6m_markers},\"boundaries\":{boundaries}}}}}",
            file_bytes.len(),
            entries.len(),
            codec_counts[0],
            codec_counts[1],
            codec_counts[2],
            total_slices.saturating_sub(total_full_kf),
        );
        return Ok(0);
    }

    println!("File:          {} ({} bytes, header {}B)", path.display(), file_bytes.len(), FILE_HEADER_BYTES);
    println!("Timeline:      {duration_sec:.3} s (origin {origin_ns} ns -> end {end_ns} ns)");
    println!(
        "Chunks:        {} (Codec0/Stored: {}, Codec1/Zstd: {}, Codec2/SeededDict: {})",
        entries.len(), codec_counts[0], codec_counts[1], codec_counts[2]
    );
    println!(
        "Payload:       {total_raw} B raw -> {total_stored} B stored ({ratio:.2}x compression)"
    );
    println!(
        "Slices:        {total_slices} ({total_full_kf} full keyframes, {} diff keyframes)",
        total_slices.saturating_sub(total_full_kf)
    );
    println!(
        "ScrollIndex:   {total_scroll_refs} entries ({op_scrolls} OP_SCROLL, {bm6r_markers} BM6R sub-rect/resize, {bm6m_markers} BM6M in-place, {boundaries} boundaries)"
    );

    if verbose && !chunk_rows.is_empty() {
        println!("\n  #  Ver  Start(s)  Codec      Raw(B)   Stored(B)  Slices(Full)  Glyphs  Scrolls(BM6R)");
        for (idx, c) in chunk_rows.iter().enumerate() {
            let cname = match c.2 { 0 => "Stored", 1 => "Zstd  ", 2 => "Seeded", _ => "Other " };
            let base_tag = if c.7.is_some() { "+base" } else { "     " };
            println!(
                " {:2}  v{:<2}  {:8.2}  {cname}  {:9}   {:9}    {:2} ({:2}){base_tag}  {:6}   {:5} ({})",
                idx, c.0, c.1, c.3, c.4, c.5, c.6, c.8, c.9, c.10
            );
        }
    }
    Ok(0)
}
