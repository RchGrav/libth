//! §12.1 and §12.2: the file header and the frame every record has.
//!
//! An archive is a 32-byte header and then records, one after another,
//! appended and never rewritten. Each record carries a checksum of its
//! header and one of its payload, so damage is found where it is and not
//! where it first causes harm.

use crate::crc::crc32c;
use crate::io::Storage;
use crate::{Error, Result};

pub const FILE_MAGIC: &[u8; 8] = b"THST0001";
pub const FILE_HEADER_LEN: u64 = 32;
pub const RECORD_MAGIC: &[u8; 4] = b"THR1";
pub const RECORD_HEADER_LEN: u64 = 32;

pub const KIND_PAGE: u16 = 1;
pub const KIND_COMPONENT: u16 = 2;
pub const KIND_RUN: u16 = 3;
pub const KIND_SPAN: u16 = 4;
pub const KIND_GOP: u16 = 5;
pub const KIND_INDEX_NODE: u16 = 6;
pub const KIND_COMMIT: u16 = 7;

/// The most one record's payload may be. Nothing the format defines comes
/// near it; the bound is here so a forged length cannot ask for memory the
/// archive has no right to (§16).
pub const MAX_PAYLOAD: u64 = 64 * 1024 * 1024;

/// §12.1. Version 4 writes each transaction's changes in planes (§6.2,
/// A15). Version 3 wrote anchors with their cells in planes (§5.2) and the
/// journals of a second, or of the seconds between two checkpoints, as one
/// group (§12.3). Earlier versions are not read.
pub const FILE_VERSION: u16 = 4;

pub fn write_file_header(io: &mut dyn Storage, session_id: &[u8; 16]) -> Result<()> {
    let mut h = Vec::with_capacity(FILE_HEADER_LEN as usize);
    h.extend_from_slice(FILE_MAGIC);
    h.extend_from_slice(&FILE_VERSION.to_le_bytes());
    h.extend_from_slice(&(FILE_HEADER_LEN as u16).to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes()); // flags
    h.extend_from_slice(session_id);
    if io.append(&h)? != 0 {
        return Err(Error::InvalidArg); // a header starts a file; this one had bytes
    }
    Ok(())
}

pub fn read_file_header(io: &dyn Storage) -> Result<[u8; 16]> {
    let mut h = [0u8; FILE_HEADER_LEN as usize];
    io.read_at(0, &mut h).map_err(|_| Error::Corrupt)?;
    if &h[0..8] != FILE_MAGIC {
        return Err(Error::Corrupt);
    }
    // A later version is not damage: it is a file this reader cannot read.
    if u16::from_le_bytes([h[8], h[9]]) != FILE_VERSION || u16::from_le_bytes([h[10], h[11]]) != FILE_HEADER_LEN as u16 || h[12..16] != [0; 4] {
        return Err(Error::Unsupported);
    }
    Ok(h[16..32].try_into().unwrap())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RecordHeader {
    pub kind: u16,
    pub sequence: u64,
    pub payload_length: u64,
}

/// Appends records, numbering them from 1 (§12.2).
pub struct RecordWriter {
    pub next_sequence: u64,
}

impl RecordWriter {
    pub fn new(next_sequence: u64) -> RecordWriter {
        RecordWriter { next_sequence }
    }

    /// Returns the offset of the record, which is how other records name it.
    pub fn append(&mut self, io: &mut dyn Storage, kind: u16, payload: &[u8]) -> Result<u64> {
        let mut rec = Vec::with_capacity(RECORD_HEADER_LEN as usize + payload.len());
        rec.extend_from_slice(RECORD_MAGIC);
        rec.extend_from_slice(&kind.to_le_bytes());
        rec.extend_from_slice(&0u16.to_le_bytes()); // flags
        rec.extend_from_slice(&self.next_sequence.to_le_bytes());
        rec.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        rec.extend_from_slice(&crc32c(payload).to_le_bytes());
        let header_crc = crc32c(&rec[0..28]);
        rec.extend_from_slice(&header_crc.to_le_bytes());
        rec.extend_from_slice(payload);
        let at = io.append(&rec)?;
        self.next_sequence += 1;
        Ok(at)
    }
}

/// Reads and checks the record at `offset`. `end` is where trusted bytes
/// stop: the committed end of the file, or the offset of the record that
/// named this one (§12.4: a record only ever points backward).
pub fn read_record(io: &dyn Storage, offset: u64, end: u64) -> Result<(RecordHeader, Vec<u8>)> {
    if offset < FILE_HEADER_LEN || offset.checked_add(RECORD_HEADER_LEN).is_none_or(|e| e > end) {
        return Err(Error::Corrupt);
    }
    let mut h = [0u8; RECORD_HEADER_LEN as usize];
    io.read_at(offset, &mut h).map_err(|_| Error::Corrupt)?;
    let stored_header_crc = u32::from_le_bytes(h[28..32].try_into().unwrap());
    if &h[0..4] != RECORD_MAGIC || crc32c(&h[0..28]) != stored_header_crc {
        return Err(Error::Corrupt);
    }
    let kind = u16::from_le_bytes([h[4], h[5]]);
    let flags = u16::from_le_bytes([h[6], h[7]]);
    let sequence = u64::from_le_bytes(h[8..16].try_into().unwrap());
    let payload_length = u64::from_le_bytes(h[16..24].try_into().unwrap());
    let payload_crc = u32::from_le_bytes(h[24..28].try_into().unwrap());
    let fits = payload_length <= MAX_PAYLOAD
        && offset
            .checked_add(RECORD_HEADER_LEN)
            .and_then(|o| o.checked_add(payload_length))
            .is_some_and(|o| o <= end);
    if !(KIND_PAGE..=KIND_COMMIT).contains(&kind) || flags != 0 || sequence == 0 || !fits {
        return Err(Error::Corrupt);
    }
    let mut payload = vec![0u8; payload_length as usize];
    io.read_at(offset + RECORD_HEADER_LEN, &mut payload).map_err(|_| Error::Corrupt)?;
    if crc32c(&payload) != payload_crc {
        return Err(Error::Corrupt);
    }
    Ok((RecordHeader { kind, sequence, payload_length }, payload))
}
