//! End-to-end verification of Format 6 live streaming (`StreamHost` / `StreamClient`),
//! late-joiner mid-slice and cross-chunk `Bootstrap`, local `.th6` stream archival,
//! and bidirectional mouse, resize and keyboard input.

use std::os::unix::net::UnixStream;
use std::thread;

use th::rec::file::Recording;
use th::rec::playhead::Playhead;
use th::rec::recorder::{CellIn, Recorder};
use th::rec::stream::{
    decode_packet, encode_packet, parse_terminal_input, read_packet, write_packet, ClientHello,
    InputEvent, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseKind, StreamClient,
    StreamHost, StreamPacket, Subscriber, TerminalRenderer, CAP_INPUT_KEYS, CAP_INPUT_MOUSE,
    CAP_RESIZE, STREAM_MAGIC,
};
use th::rec::CHUNK_BEATS;
use th::BEAT_NS;

fn assert_frames_equal(
    a_f: &th::rec::frame::Frame,
    a_g: &th::rec::moves::Glyphs,
    b_f: &th::rec::frame::Frame,
    b_g: &th::rec::moves::Glyphs,
) {
    assert_eq!((a_f.rows, a_f.cols, a_f.active), (b_f.rows, b_f.cols, b_f.active));
    assert_eq!(a_f.cursor, b_f.cursor);
    assert_eq!(a_f.cursor_flags, b_f.cursor_flags);
    assert_eq!(a_f.extra, b_f.extra);
    for s in 0..2 {
        for idx in 0..a_f.cells() {
            let ca = a_f.screens[s].cell(idx);
            let cb = b_f.screens[s].cell(idx);
            assert_eq!(a_g.text(ca[0]), b_g.text(cb[0]), "glyph mismatch at screen {s} cell {idx}");
            assert_eq!(ca[1..], cb[1..], "style mismatch at screen {s} cell {idx}");
        }
    }
}

#[test]
fn live_tail_streaming_late_bootstrap_slice_and_chunk_rotation_and_archival() {
    let origin = 5_000_000_000u64;
    let mut rec = Recorder::new(16, 60, origin);
    let mut host = StreamHost::new(
        CAP_INPUT_KEYS | CAP_INPUT_MOUSE | CAP_RESIZE,
        "live-stream-session",
    );

    let archive_path = std::env::temp_dir().join(format!("th-stream-client-{}.th6", std::process::id()));
    let _ = std::fs::remove_file(&archive_path);

    let mut sub_full = Subscriber::new();
    let mut client_full = StreamClient::new(16, 60);
    client_full.enable_archive(&archive_path, origin, 3).unwrap();

    // Deliver ServerHello to initial subscriber.
    let hello_bytes = encode_packet(&host.hello(&rec), Some(3)).unwrap();
    client_full.apply(decode_packet(&hello_bytes).unwrap().0).unwrap();

    let mut sub_late = Subscriber::new();
    let mut client_late: Option<StreamClient> = None;

    // Exercise beats across:
    // - normal sub-slice incremental deltas (beats 1..30)
    // - late joiner attaching mid-slice at beat 18 (with non-ASCII CJK glyphs & active colours)
    // - output on either side of the former 15-second checkpoint
    // - 4-minute chunk seal & new chunk rotation (beat CHUNK_BEATS + 8 = 3848)
    let schedule: Vec<u64> = (1..=30)
        .chain([239, 240, 242, 245, CHUNK_BEATS - 1])
        .chain([CHUNK_BEATS + 1, CHUNK_BEATS + 4, CHUNK_BEATS + 8])
        .collect();

    for &b in &schedule {
        let now = origin + b * BEAT_NS;
        rec.begin_change();
        for r in 0..14u16 {
            let line = format!("beat={b:04} row={r:02} 漢字 stream-ok");
            let mut cells = Vec::new();
            for ch in line.chars() {
                let mut tmp = [0u8; 4];
                let s = ch.encode_utf8(&mut tmp).as_bytes().to_vec();
                let w = if (ch as u32) >= 0x2e80 { 2 } else { 1 };
                cells.push((s, w));
            }
            let mut col = 0u16;
            for (bytes, w) in &cells {
                if col + *w > 60 {
                    break;
                }
                let attr = if *w == 2 { 2 << 12 } else { 0 };
                rec.write(
                    now,
                    r,
                    col,
                    &[CellIn {
                        text: bytes,
                        fg: 1 + ((b as u32 + u32::from(r)) % 15),
                        bg: if r == 0 { th::rec::color_rgb(0x10, 0x20, 0x30) } else { 0 },
                        attr,
                        ..Default::default()
                    }],
                )
                .unwrap();
                if *w == 2 && col + 1 < 60 {
                    rec.write(now, r, col + 1, &[CellIn::default()]).unwrap();
                }
                col += *w;
            }
        }
        rec.extra(now, b"\0BM6T\x86\x02\0\x01\x02dual-stream").unwrap();
        rec.cursor(now, (b % 14) as u16, 4).unwrap();
        rec.try_end_change().unwrap();

        // Harvest any sealed chunks into StreamHost before polling subscribers.
        host.harvest_recorder(&mut rec).unwrap();

        for pkt in host.poll_subscriber(&rec, &mut sub_full).unwrap() {
            let wire = encode_packet(&pkt, Some(1)).unwrap();
            let (decoded, used) = decode_packet(&wire).unwrap();
            assert_eq!(used, wire.len());
            client_full.apply(decoded).unwrap_or_else(|e| panic!("client_full failed at b={b}: {e:?}"));
        }
        assert_frames_equal(client_full.frame(), client_full.glyphs(), rec.frame(), rec.glyphs());

        if b == 18 {
            // Connect a late-joining viewer right in the middle of Slice 0!
            let mut late = StreamClient::new(1, 1);
            late.apply(host.hello(&rec)).unwrap();
            let boot = host.bootstrap(&rec, &mut sub_late);
            let wire = encode_packet(&boot, Some(3)).unwrap();
            late.apply(decode_packet(&wire).unwrap().0).unwrap();
            assert_frames_equal(late.frame(), late.glyphs(), rec.frame(), rec.glyphs());
            assert!(late.mouse_reporting());
            assert_eq!(late.title(), Some("dual-stream"));
            client_late = Some(late);
        } else if let Some(ref mut late) = client_late {
            for pkt in host.poll_subscriber(&rec, &mut sub_late).unwrap() {
                let wire = encode_packet(&pkt, Some(1)).unwrap();
                late.apply(decode_packet(&wire).unwrap().0).unwrap();
            }
            assert_frames_equal(late.frame(), late.glyphs(), rec.frame(), rec.glyphs());
        }
    }

    // Exercise TerminalRenderer ANSI diff output without panics or empty output.
    let mut renderer = TerminalRenderer::new();
    let mut ansi = Vec::new();
    renderer.render_frame(client_full.frame(), client_full.glyphs(), &mut ansi);
    assert!(ansi.starts_with(b"\x1b[?2026h"));
    assert!(ansi.ends_with(b"\x1b[?2026l"));
    let mut ansi_noop = Vec::new();
    renderer.render_frame(client_full.frame(), client_full.glyphs(), &mut ansi_noop);
    assert!(ansi_noop.len() < 40, "unchanged frame should emit no cell writes");

    // Finish stream and verify client's archived .th6 opens and replays cleanly.
    let end_ns = origin + (CHUNK_BEATS + 9) * BEAT_NS;
    rec.finish().unwrap();
    host.harvest_recorder(&mut rec).unwrap();
    for pkt in host.poll_subscriber(&rec, &mut sub_full).unwrap() {
        client_full.apply(pkt).unwrap();
    }
    client_full.apply(StreamPacket::End { end_ns, exit_code: 0 }).unwrap();
    assert_eq!(client_full.ended(), Some((end_ns, 0)));

    let mut archived = Recording::open(&archive_path).unwrap();
    assert_eq!(archived.chunks().len(), 2);
    let mut ph = Playhead::default();
    let final_f = ph.seek(&mut archived, end_ns, false).unwrap().clone();
    let _ = archived.glyphs_at(end_ns - BEAT_NS).unwrap();
    assert_eq!((final_f.rows, final_f.cols), (16, 60));

    let _ = std::fs::remove_file(&archive_path);
}

#[test]
fn bidirectional_mouse_keyboard_and_resize_over_unix_socket() {
    let (mut srv_sock, mut cli_sock) = UnixStream::pair().unwrap();

    let server = thread::spawn(move || {
        let pkt = read_packet(&mut srv_sock).unwrap();
        assert_eq!(
            pkt,
            StreamPacket::ClientHello(ClientHello {
                want_bootstrap: true,
                readonly: false,
                rows: 24,
                cols: 80,
            })
        );

        let mut rec = Recorder::new(24, 80, 1_000_000_000);
        let host = StreamHost::new(CAP_INPUT_KEYS | CAP_INPUT_MOUSE | CAP_RESIZE, "duplex");
        let mut sub = Subscriber::new();
        write_packet(&mut srv_sock, &host.hello(&rec), None).unwrap();
        write_packet(&mut srv_sock, &host.bootstrap(&rec, &mut sub), Some(1)).unwrap();

        assert!(host.poll_subscriber(&rec, &mut sub).unwrap().is_empty());

        let mut received_vt = Vec::new();
        let mut resizes = Vec::new();
        loop {
            match read_packet(&mut srv_sock).unwrap() {
                StreamPacket::Input(ev) => {
                    if let InputEvent::Resize { rows, cols } = ev {
                        resizes.push((rows, cols));
                        rec.resize(1_000_000_000 + BEAT_NS, rows, cols).unwrap();
                    } else {
                        received_vt.extend_from_slice(&ev.to_vt_bytes(true));
                    }
                    // Echo received byte count onto row 0 of the Format 6 stream!
                    let msg = format!("rx={} resizes={}", received_vt.len(), resizes.len());
                    rec.begin_change();
                    for (i, b) in msg.bytes().enumerate() {
                        let s = [b];
                        rec.write(
                            1_000_000_000 + 2 * BEAT_NS,
                            0,
                            i as u16,
                            &[CellIn { text: &s, ..Default::default() }],
                        )
                        .unwrap();
                    }
                    rec.try_end_change().unwrap();
                    for delta in host.poll_subscriber(&rec, &mut sub).unwrap() {
                        write_packet(&mut srv_sock, &delta, None).unwrap();
                    }
                }
                StreamPacket::Ping(ts) => {
                    write_packet(&mut srv_sock, &StreamPacket::Pong(ts), None).unwrap();
                    write_packet(
                        &mut srv_sock,
                        &StreamPacket::End { end_ns: 1_000_000_000 + 3 * BEAT_NS, exit_code: 0 },
                        None,
                    )
                    .unwrap();
                    break;
                }
                other => panic!("unexpected packet on server: {other:?}"),
            }
        }
        (received_vt, resizes)
    });

    std::io::Write::write_all(&mut cli_sock, STREAM_MAGIC).unwrap();
    write_packet(
        &mut cli_sock,
        &StreamPacket::ClientHello(ClientHello {
            want_bootstrap: true,
            readonly: false,
            rows: 24,
            cols: 80,
        }),
        None,
    )
    .unwrap();

    let mut client = StreamClient::new(24, 80);
    // An idle stream contains only the greeting and bootstrap.
    for _ in 0..2 {
        client.apply(read_packet(&mut cli_sock).unwrap()).unwrap();
    }
    assert_eq!(client.hello().unwrap().capabilities, CAP_INPUT_KEYS | CAP_INPUT_MOUSE | CAP_RESIZE);

    // Parse realistic raw terminal input (Ctrl-C, UTF-8 text, Up arrow, SGR mouse press+drag+release+wheel, bracketed paste)
    let raw_tty_bytes = b"\x03hi\x1b[A\x1b[<0;15;8M\x1b[<32;20;8M\x1b[<0;20;8m\x1b[<64;10;5M\x1b[200~pasted\x1b[201~";
    let parsed = parse_terminal_input(raw_tty_bytes);
    assert_eq!(
        parsed[0],
        InputEvent::Key {
            code: KeyCode::Char('c'),
            mods: KeyModifiers { ctrl: true, ..Default::default() },
        }
    );
    assert_eq!(
        parsed[4],
        InputEvent::Mouse(MouseEvent {
            kind: MouseKind::Press(MouseButton::Left),
            col: 14,
            row: 7,
            mods: KeyModifiers::default(),
        })
    );
    assert_eq!(
        parsed[7],
        InputEvent::Mouse(MouseEvent {
            kind: MouseKind::WheelUp,
            col: 9,
            row: 4,
            mods: KeyModifiers::default(),
        })
    );
    assert_eq!(parsed[8], InputEvent::Paste(b"pasted".to_vec()));

    for ev in parsed {
        write_packet(&mut cli_sock, &StreamPacket::Input(ev), None).unwrap();
    }
    write_packet(&mut cli_sock, &StreamPacket::Input(InputEvent::Resize { rows: 30, cols: 100 }), None).unwrap();
    write_packet(&mut cli_sock, &StreamPacket::Ping(42), None).unwrap();

    while client.ended().is_none() {
        let pkt = read_packet(&mut cli_sock).unwrap();
        client.apply(pkt).unwrap();
    }

    assert_eq!((client.frame().rows, client.frame().cols), (30, 100));
    let (srv_vt, srv_resizes) = server.join().unwrap();
    assert_eq!(srv_vt, raw_tty_bytes);
    assert_eq!(srv_resizes, vec![(30, 100)]);
}

#[test]
fn sealed_chunk_includes_the_suffix_since_the_last_live_packet() {
    for partial in [true, false] {
        let mut host = StreamHost::new(0, "seal");
        let mut sub = Subscriber::new();
        let mut rec = Recorder::new(4, 80, 0);
        let mut rx = StreamClient::new(4, 80);
        rx.apply(host.bootstrap(&rec, &mut sub)).unwrap();
        for i in 0..12u64 {
            rec.begin_ordered();
            for col in 0..80u16 {
                let g = [b'a' + ((i + u64::from(col)) % 26) as u8];
                let c = CellIn { text: &g, ..Default::default() };
                rec.write(i * BEAT_NS, 0, col, &[c]).unwrap();
            }
            rec.try_end_change().unwrap();
            if partial && i == 3 {
                for packet in host.poll_subscriber(&rec, &mut sub).unwrap() {
                    rx.apply(packet).unwrap();
                }
            }
        }
        rec.finish().unwrap();
        host.harvest_recorder(&mut rec).unwrap();
        let packets = host.poll_subscriber(&rec, &mut sub).unwrap();
        assert_eq!(packets.len(), 1);
        let packet = &packets[0];
        let raw = encode_packet(packet, None).unwrap();
        let packed = encode_packet(packet, Some(1)).unwrap();
        rx.apply(decode_packet(&packed).unwrap().0).unwrap();
        assert!(rx.frame() == rec.frame(), "missing final writes, partial={partial}");
        assert!(packed.len() < raw.len());
        assert!(host.poll_subscriber(&rec, &mut sub).unwrap().is_empty());
    }
}

#[test]
fn sealed_mouse_and_overwrites_play_without_a_tail_packet() {
    for first in [0, CHUNK_BEATS] {
        let mut rec = Recorder::new(16, 80, 0);
        let mut host = StreamHost::new(0, "seal");
        let mut sub = Subscriber::new();
        let mut rx = StreamClient::new(16, 80);
        if first != 0 {
            rx.apply(host.bootstrap(&rec, &mut sub)).unwrap();
        }
        let at = first * BEAT_NS;
        for glyph in b"|/-\\".iter().cycle().take(1536) {
            let c = CellIn { text: std::slice::from_ref(glyph), ..Default::default() };
            rec.write(at, 0, 0, &[c]).unwrap();
        }
        let next = at + 240 * BEAT_NS;
        rec.mouse(next, 0, 7, 3).unwrap();
        rec.mouse(next, 4, 7, 3).unwrap();
        rec.mouse(next, 11, 17, 5).unwrap();
        rec.finish().unwrap();
        host.harvest_recorder(&mut rec).unwrap();
        let packets = host.poll_subscriber(&rec, &mut sub).unwrap();
        assert!(matches!(packets.as_slice(), [StreamPacket::ChunkSealed(_)]));
        for packet in packets {
            rx.apply(packet).unwrap();
        }
        assert!(rx.frame() == rec.frame());
        assert_eq!((rx.mouse_state().x, rx.mouse_state().y), (17, 5));
    }
}

#[test]
fn fragmented_greeting_and_single_recording_format() {
    let hello = StreamPacket::ClientHello(ClientHello {
        want_bootstrap: true, readonly: true, rows: 24, cols: 80,
    });
    let bare = encode_packet(&hello, None).unwrap();
    let mut wire = Vec::from(STREAM_MAGIC);
    wire.extend_from_slice(&bare);
    for n in 0..wire.len() {
        assert!(matches!(decode_packet(&wire[..n]), Err(th::Error::Eof)), "prefix {n}");
    }
    assert_eq!(decode_packet(&wire).unwrap(), (hello.clone(), wire.len()));
    assert_eq!(decode_packet(&bare).unwrap(), (hello, bare.len()));

    // Tag 5 used to carry a second logical archive. Reject even a valid CRC.
    let mut legacy = encode_packet(&StreamPacket::Pong(0), None).unwrap();
    legacy[2] = 5;
    let sum = th::crc::crc32c(&[&legacy[..8], &legacy[12..]].concat());
    legacy[8..12].copy_from_slice(&sum.to_le_bytes());
    assert!(matches!(decode_packet(&legacy), Err(th::Error::Unsupported)));
}

#[test]
fn late_archive_is_playable_when_the_first_chunk_depends_on_an_earlier_frame() {
    let mut rec = Recorder::new(8, 80, 0);
    let row: Vec<_> = (0..80).map(|n| CellIn {
        text: if n % 2 == 0 { "λ".as_bytes() } else { b"B" },
        fg: n + 1,
        ..Default::default()
    }).collect();
    for r in 0..8 {
        rec.write(0, r, 0, &row).unwrap();
    }
    let width = CHUNK_BEATS * BEAT_NS;
    rec.write(width, 1, 1, &[CellIn { text: b"C", ..Default::default() }]).unwrap();
    rec.write(width * 2, 2, 2, &[CellIn { text: b"D", ..Default::default() }]).unwrap();
    let _ = rec.take_chunks();
    assert!(rec.tail().unwrap().base.is_some(), "late join must need a base");
    let mut host = StreamHost::new(0, "late");
    let mut sub = Subscriber::new();
    let mut rx = StreamClient::default();
    let path = std::env::temp_dir().join(format!("th-late-{}.th6", std::process::id()));
    let _ = std::fs::remove_file(&path);
    rx.enable_archive(&path, 0, 3).unwrap();
    rx.apply(host.bootstrap(&rec, &mut sub)).unwrap();
    rec.write(width * 3, 3, 3, &[CellIn { text: b"E", ..Default::default() }]).unwrap();
    rec.finish().unwrap();
    host.harvest_recorder(&mut rec).unwrap();
    for packet in host.poll_subscriber(&rec, &mut sub).unwrap() {
        rx.apply(packet).unwrap();
    }
    let end_ns = width * 3 + BEAT_NS;
    rx.apply(StreamPacket::End { end_ns, exit_code: 0 }).unwrap();
    assert_frames_equal(rx.frame(), rx.glyphs(), rec.frame(), rec.glyphs());
    let mut archive = Recording::open(&path).unwrap();
    assert_eq!(archive.chunks().len(), 2);
    let mut ph = Playhead::default();
    let f = ph.seek(&mut archive, end_ns, false).unwrap().clone();
    assert_frames_equal(&f, archive.glyphs_at(end_ns - BEAT_NS).unwrap(), rec.frame(), rec.glyphs());
    std::fs::remove_file(path).unwrap();
}
