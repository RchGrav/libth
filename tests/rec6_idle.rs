use th::rec::{file::Recording, recorder::CellIn, save::FileRecorder};
use th::BEAT_NS as B;

#[test]
fn skip_whole_gaps_strictly_over_threshold_both_ways() {
    let path = std::env::temp_dir().join(format!("idle-{}.th6", std::process::id()));
    let origin = 123456789;
    let time = |beat: u64| origin + beat * B;
    let mut writer = FileRecorder::create(&path, 4, 80, origin, 3).unwrap();
    for (i, beat) in [0, 2, 34, 67, 307, 548, 11525].into_iter().enumerate() {
        let text = [b'A' + i as u8];
        writer.recorder().write(time(beat), 0, 0, &[CellIn { text: &text, ..Default::default() }]).unwrap();
    }
    writer.finish(time(11526)).unwrap();
    let mut rec = Recording::open(&path).unwrap();
    let mut advance = |from, to, limit| rec.idle_target(time(from), time(to), origin, time(11526), limit).unwrap();
    assert_eq!(advance(0, 1, 0), time(1));
    assert_eq!(advance(0, 1, 1), time(2));
    assert_eq!(advance(0, 3, 1), time(67));
    assert_eq!(advance(2, 3, 32), time(3)); // exactly two seconds
    assert_eq!(advance(34, 35, 32), time(67)); // one beat over
    assert_eq!(advance(67, 66, 32), time(34));
    assert_eq!(advance(67, 68, 240), time(68));
    assert_eq!(advance(307, 308, 240), time(548));
    assert_eq!(advance(548, 549, 240), time(11525));
    assert_eq!(advance(11525, 11524, 1), time(548));
    assert_eq!(advance(11526, 11519, 1), origin);
    assert_eq!(rec.idle_target(time(34), time(35)+13, origin, time(11526), 32).unwrap(), time(67)+13);
    assert_eq!(rec.idle_target(time(67), time(67)-13, origin, time(11526), 32).unwrap(), time(35)-13);
    assert_eq!(rec.idle_target(time(34), time(35), origin, time(60), 1).unwrap(), time(60));
    std::fs::remove_file(path).unwrap();
}
