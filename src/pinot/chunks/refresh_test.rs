#![cfg(unix)]
use std::{ffi::c_void, fs};
use crate::{
    ffi_rec::*,
    pinot::{
        chunks::{linked::ChunkList, ChunkWriter},
        recorder::PinotRecorder,
        vt::PinotVt,
        Codec,
    },
};

struct Source {
    files: ChunkList,
    bytes: usize,
}
unsafe extern "C" fn size(ctx: *mut c_void, _: i32, n: *mut u64) -> i32 {
    unsafe {
        *n = (*(ctx as *mut Source)).files.size;
    }
    0
}
unsafe extern "C" fn read(ctx: *mut c_void, _: i32, at: u64, bytes: *mut c_void, n: usize) -> i32 {
    let src = unsafe { &mut *ctx.cast::<Source>() };
    src.bytes += n;
    i32::from(
        src.files
            .read(at, unsafe {
                std::slice::from_raw_parts_mut(bytes.cast(), n)
            })
            .is_err(),
    )
}
#[test]
fn refresh_reads_only_new_ranges_on_the_link() {
    let path = std::env::temp_dir().join(format!("pinot-refresh-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let mut writer = ChunkWriter::new(&path, 123).unwrap();
    let mut rec = PinotRecorder::new(24, 80, Codec::Stored);
    let mut vt = PinotVt::new(24, 80);
    let mut append = |beat| {
        vt.feed(&mut rec, b"plain text over a remote link\r\n");
        let f = rec.commit_beat(beat).unwrap();
        writer.append(&rec, &f).unwrap();
    };
    for i in 0..200 {
        append(i);
    }
    let mut src = Source {
        files: ChunkList::open(&path).unwrap(),
        bytes: 0,
    };
    let io = th_play_io {
        ctx: std::ptr::addr_of_mut!(src).cast(),
        size: Some(size),
        read_at: Some(read),
    };
    let mut p = std::ptr::null_mut();
    unsafe {
        assert_eq!(th_play_open_chunks(&io, src.files.size, &mut p), 0);
        for i in [200, 201, 3840, 3841, 7680] {
            let before = src.files.size;
            append(i);
            src.files = ChunkList::open(&path).unwrap();
            src.bytes = 0;
            assert_eq!(th_play_refresh(p), 0);
            assert!(
                src.bytes as u64 <= src.files.size - before + 16,
                "beat {i} re-read {} B",
                src.bytes
            );
        }
        th_play_close(p);
    }
    drop(writer);
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn rejects_legacy_pnch005_chunk_header() {
    let mut header = [0u8; super::HEADER];
    header[..7].copy_from_slice(b"PNCH005");
    header[8..10].copy_from_slice(&24u16.to_le_bytes());
    header[10..12].copy_from_slice(&80u16.to_le_bytes());
    let err = super::Header::read(&header).err().expect("PNCH005 must be rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
}
