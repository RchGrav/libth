//! Spool mode: a recording made on one machine and put together on
//! another (`FileRecorder::spool`, `receive::Receiver`).

use std::fs;
use std::path::{Path, PathBuf};

use th::rec::file::Recording;
use th::rec::frame::Frame;
use th::rec::receive::Receiver;
use th::rec::recorder::CellIn;
use th::rec::save::{recover, FileRecorder};
use th::rec::color_indexed;
use th::BEAT_NS;

const ORIGIN: u64 = 1_000;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

/// One change at a random place, mostly a beat or less after the last,
/// sometimes minutes later. Gives the beat it landed in.
fn step(r: &mut Rng, fr: &mut FileRecorder, beat: &mut u64) {
    *beat += match r.below(40) {
        0 => 16 * 60 * 3,
        1..=4 => 16 * 10,
        5..=20 => 1,
        _ => 0,
    };
    let now = ORIGIN + *beat * BEAT_NS + r.below(BEAT_NS);
    let rec = fr.recorder();
    match r.below(12) {
        0 => rec.scroll(now, 0, 23, 1).unwrap(),
        1 => rec.cursor(now, r.below(24) as u16, r.below(80) as u16).unwrap(),
        _ => {
            let text = ["a", "é", "漢", "#"][r.below(4) as usize].as_bytes();
            let cell = CellIn { text, fg: color_indexed(r.below(8) as u8), bg: 0, attr: 0, underline_color: 0, link: 0 };
            let n = 1 + r.below(20) as usize;
            rec.write(now, r.below(24) as u16, r.below(60) as u16, &vec![cell; n]).unwrap();
        }
    }
}

fn shoot(shots: &mut Vec<(u64, Frame)>, beat: u64, f: &Frame) {
    if shots.last().is_some_and(|s| s.0 == beat) {
        shots.pop();
    }
    shots.push((beat, f.clone()));
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("th-spool-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn beside(p: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", p.display()))
}

/// The closed chunks a spool holds, oldest first.
fn chunks(spool: &Path) -> Vec<PathBuf> {
    let prefix = format!("{}.chunk-", spool.file_name().unwrap().to_str().unwrap());
    let mut out: Vec<PathBuf> = fs::read_dir(spool.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_str().unwrap();
            n.starts_with(&prefix) && !n.ends_with(".part")
        })
        .collect();
    out.sort();
    out
}

/// What a host does after each flush: sends the closed chunks, oldest
/// first, then the tail as it stands, and deletes each chunk the other
/// machine has. `twice` sends every chunk a second time, as after a
/// connection lost before its acknowledgment.
fn deliver(spool: &Path, here: &Path, rx: &mut Receiver, twice: bool) {
    for c in chunks(spool) {
        let bytes = fs::read(&c).unwrap();
        rx.chunk(&bytes).unwrap();
        if twice {
            rx.chunk(&bytes).unwrap();
        }
        fs::remove_file(&c).unwrap();
    }
    match fs::read(beside(spool, ".tail")) {
        Ok(t) => fs::write(beside(here, ".tail"), t).unwrap(),
        Err(_) => assert!(!beside(here, ".tail").exists() || chunks(spool).is_empty()),
    }
}

#[test]
fn a_spooled_recording_is_put_together_on_the_other_machine() {
    let (there, here) = (dir("there"), dir("here"));
    let (spool, file) = (there.join("t.th6"), here.join("t.th6"));
    let mut fr = FileRecorder::spool(&spool, 24, 80, ORIGIN).unwrap();
    fs::copy(&spool, &file).unwrap();
    let mut rx = Receiver::open(&file, 3).unwrap();
    let (mut r, mut beat, mut shots) = (Rng(7), 0u64, Vec::new());
    let mut checked = 0;
    while beat < 25 * 60 * 16 {
        step(&mut r, &mut fr, &mut beat);
        fr.flush().unwrap();
        shoot(&mut shots, beat, fr.recorder().frame());
        // Nothing is compressed there: the file holds its header alone.
        assert_eq!(fs::metadata(&spool).unwrap().len(), 16);
        deliver(&spool, &file, &mut rx, beat > 12 * 60 * 16);
        if beat > (checked + 5) * 60 * 16 {
            // The recording plays here while it is made.
            checked = beat / (60 * 16);
            let mut live = Recording::open(&file).unwrap();
            assert_eq!(&live.seek(ORIGIN + beat * BEAT_NS, None).unwrap(), fr.recorder().frame(), "live, beat {beat}");
        }
        if beat > 17 * 60 * 16 && checked < 100 {
            // This machine stops and opens the file again.
            checked = 100;
            drop(rx);
            rx = Receiver::open(&file, 3).unwrap();
        }
    }
    let end_ns = ORIGIN + (beat + 20) * BEAT_NS;
    fr.finish(end_ns).unwrap();
    assert!(!beside(&spool, ".tail").exists());
    deliver(&spool, &file, &mut rx, false);
    assert!(!beside(&file, ".tail").exists(), "the last chunk took the tail's place");
    let end = fs::read(beside(&spool, ".end")).unwrap();
    rx.finish(u64::from_le_bytes(end.try_into().unwrap())).unwrap();

    let mut rec = Recording::open(&file).unwrap();
    assert_eq!(rec.end_ns().unwrap(), end_ns);
    assert!(rec.chunks().len() > 4);
    for (b, want) in &shots {
        assert_eq!(&rec.seek(ORIGIN + b * BEAT_NS, None).unwrap(), want, "beat {b}");
    }
    let _ = fs::remove_dir_all(there);
    let _ = fs::remove_dir_all(here);
}

#[test]
fn a_chunk_received_but_not_put_in_the_file_goes_in_after_a_stop() {
    let (there, here) = (dir("cut-there"), dir("cut-here"));
    let (spool, file) = (there.join("t.th6"), here.join("t.th6"));
    let mut fr = FileRecorder::spool(&spool, 24, 80, ORIGIN).unwrap();
    fs::copy(&spool, &file).unwrap();
    let (mut r, mut beat, mut shots) = (Rng(11), 0u64, Vec::new());
    while beat < 10 * 60 * 16 {
        step(&mut r, &mut fr, &mut beat);
        fr.flush().unwrap();
        shoot(&mut shots, beat, fr.recorder().frame());
    }
    fr.finish(ORIGIN + (beat + 1) * BEAT_NS).unwrap();
    let all = chunks(&spool);
    assert!(all.len() > 2);
    // All but the last went in; the last was on disk here when this
    // machine stopped.
    let mut rx = Receiver::open(&file, 3).unwrap();
    for c in &all[..all.len() - 1] {
        rx.chunk(&fs::read(c).unwrap()).unwrap();
    }
    drop(rx);
    fs::copy(all.last().unwrap(), beside(&file, ".closing")).unwrap();
    // A reader sees it beside the file.
    let mut rec = Recording::open(&file).unwrap();
    let (b, want) = shots.last().unwrap();
    assert_eq!(&rec.seek(ORIGIN + b * BEAT_NS, None).unwrap(), want);
    // Opening again puts it in; so would recover.
    let copy = here.join("copy.th6");
    fs::copy(&file, &copy).unwrap();
    fs::copy(beside(&file, ".closing"), beside(&copy, ".closing")).unwrap();
    Receiver::open(&file, 3).unwrap().finish(ORIGIN + (beat + 1) * BEAT_NS).unwrap();
    assert!(!beside(&file, ".closing").exists());
    assert!(recover(&copy, 3).unwrap());
    for f in [&file, &copy] {
        let mut rec = Recording::open(f).unwrap();
        assert_eq!(rec.chunks().len(), all.len());
        for (b, want) in &shots {
            assert_eq!(&rec.seek(ORIGIN + b * BEAT_NS, None).unwrap(), want, "{}, beat {b}", f.display());
        }
    }
    let _ = fs::remove_dir_all(there);
    let _ = fs::remove_dir_all(here);
}

#[test]
fn file_numbers_survive_early_rollover_removal_and_silence() {
    let d = dir("numbering");
    let spool = d.join("t.th6");
    let mut writer = FileRecorder::spool(&spool, 24, 80, ORIGIN).unwrap();
    writer.recorder().extra(ORIGIN, &vec![1; 256 * 1024]).unwrap();
    writer.recorder().extra(ORIGIN + BEAT_NS, &[2]).unwrap();
    writer.flush().unwrap();
    let first = d.join("t.th6.chunk-0000000000000000-0");
    assert_eq!(chunks(&spool), std::slice::from_ref(&first));
    fs::remove_file(first).unwrap();
    let later = 3 * th::rec::CHUNK_BEATS * BEAT_NS;
    writer.recorder().extra(ORIGIN + later, &[3]).unwrap();
    writer.finish(ORIGIN + later + BEAT_NS).unwrap();
    assert_eq!(chunks(&spool), [
        d.join(format!("t.th6.chunk-{BEAT_NS:016x}-1")),
        d.join(format!("t.th6.chunk-{later:016x}-2")),
    ]);
    fs::remove_dir_all(d).unwrap();
}
