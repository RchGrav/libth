//! Run with cargo run --release --example ordered_cost on Linux or macOS.
//! Compare ordinary writes and atomic redraws on identical synthetic input.
//! CPU time covers the recorder, including motion detection and sealing.
//! Packet encoding, comparison, fixture generation and disk I/O are separate.
use th::rec::{
    file::Recording,
    recorder::{CellIn, Recorder},
    stream::{decode_packet, encode_packet, StreamClient, StreamHost, StreamPacket, Subscriber},
};
use th::BEAT_NS;

fn cpu() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is writable for the duration of this call.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut ts) },
        0
    );
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

#[derive(Default)]
struct Link {
    raw: usize,
    packed: usize,
    rx: StreamClient,
}
impl Link {
    fn send(&mut self, p: StreamPacket) {
        self.raw += encode_packet(&p, None).unwrap().len();
        let bytes = encode_packet(&p, Some(1)).unwrap();
        self.packed += bytes.len();
        let (packet, n) = decode_packet(&bytes).unwrap();
        assert_eq!(n, bytes.len());
        self.rx.apply(packet).unwrap();
    }
}

const BEATS: u16 = 128;
const ROWS: u16 = 16;
const COLS: u16 = 80;

fn measure(case: &str, ordered: bool) -> (usize, usize, usize, usize, usize, u64) {
    let mut rec = Recorder::new(ROWS, COLS, 0);
    let mut host = StreamHost::new(0, "test");
    let mut sub = Subscriber::new();
    let mut link = Link::default();
    let path = std::env::temp_dir().join(format!("th-cost-{}-{case}.th6", std::process::id()));
    assert!(!path.exists());
    link.rx.enable_archive(&path, 0, 12).unwrap();
    link.send(host.hello(&rec));
    link.send(host.bootstrap(&rec, &mut sub));
    let mut input = 0;
    let mut ns = 0;
    let mut frames = vec![];
    for b in 0..BEATS {
        let at = u64::from(b) * BEAT_NS;
        let mut rows = vec![];
        let mut log = vec![];
        match case {
            "spin" => {
                for &g in b"|/-\\|/-\\|/-\\" {
                    log.extend([13, g]);
                    rows.push((0, vec![g]));
                }
            }
            "ascii" => {
                let row =
                    format!("entry {b:04} abcdefghijklmnopqrstuvwxyz 0123456789").into_bytes();
                log.extend(&row);
                log.extend(b"\r\n");
                rows.push((b.min(ROWS - 1), row));
            }
            "dense" | "redraw" => {
                for r in 0..ROWS {
                    let n = if case == "dense" { b } else { 0 };
                    let row = format!("row {r:02} event {b:04} ")
                        .into_bytes()
                        .into_iter()
                        .chain((0..COLS).map(|c| b'!' + ((n * 17 + r * 23 + c * 13) % 90) as u8))
                        .take(COLS as usize)
                        .collect::<Vec<_>>();
                    log.extend(format!("\x1b[{};1H", r + 1).as_bytes());
                    log.extend(&row);
                    rows.push((r, row));
                }
            }
            _ => unreachable!(),
        }
        input += log.len();
        let start = cpu();
        if ordered {
            rec.begin_ordered();
        } else {
            rec.begin_change();
        }
        for (r, row) in &rows {
            if case == "spin" && !ordered {
                rec.try_end_change().unwrap();
                rec.begin_change();
            }
            for (c, g) in row.iter().enumerate() {
                rec.write(
                    at,
                    *r,
                    c as u16,
                    &[CellIn {
                        text: std::slice::from_ref(g),
                        ..Default::default()
                    }],
                )
                .unwrap();
            }
        }
        rec.try_end_change().unwrap();
        if case == "ascii" {
            if b >= ROWS - 1 {
                rec.scroll_rows(at, 0, ROWS - 1, 1, Some(0)).unwrap();
            }
            rec.cursor(at, (b + 1).min(ROWS - 1), 0).unwrap();
        }
        ns += cpu() - start;
        for p in host.poll_subscriber(&rec, &mut sub).unwrap() {
            link.send(p);
        }
        assert_eq!(rec.frame(), link.rx.frame());
        frames.push(rec.frame().clone());
    }
    let start = cpu();
    rec.finish().unwrap();
    ns += cpu() - start;
    let raw = host.harvest_recorder(&mut rec).unwrap();
    let raw_size = raw.iter().map(Vec::len).sum::<usize>();
    for p in host.poll_subscriber(&rec, &mut sub).unwrap() {
        link.send(p);
    }
    link.send(StreamPacket::End {
        end_ns: u64::from(BEATS) * BEAT_NS,
        exit_code: 0,
    });
    let disk = std::fs::metadata(&path).unwrap().len() as usize;
    let mut archive = Recording::open(&path).unwrap();
    for (i, f) in frames.iter().enumerate().rev() {
        assert_eq!(f, &archive.seek(i as u64 * BEAT_NS, None).unwrap());
    }
    std::fs::remove_file(path).unwrap();
    (input, raw_size, disk, link.raw, link.packed, ns)
}

fn main() {
    println!("case mode input raw_THK6 file_z12 wire_raw wire_z1 median_cpu_us");
    for case in ["spin", "ascii", "redraw", "dense"] {
        for ordered in [false, true] {
            let mut trials: Vec<_> = (0..5).map(|_| measure(case, ordered)).collect();
            trials.sort_by_key(|r| r.5);
            let (log, raw, disk, wire, packed, ns) = trials[2];
            let mode = if ordered { "ordered" } else { "atomic" };
            println!(
                "{case} {mode} {log} {raw} {disk} {wire} {packed} {}",
                ns / 1000
            );
        }
    }
}
