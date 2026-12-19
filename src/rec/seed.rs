//! Codec 2 uses the first 32 KiB of the first uncompressed chunk payload
//! as a raw Zstandard dictionary. Standalone exports unpack the dependency.
use super::chunk::{LeadIn, LEAD_IN};
use super::file::{Src, HEADER};
use crate::{Error, Result};

pub(super) const SEEDED: u8 = 2;

pub(super) fn dictionary(record: &[u8]) -> Result<Vec<u8>> {
    let head = LeadIn::parse(record)?;
    let data = record.get(LEAD_IN..head.len()).ok_or(Error::Corrupt)?;
    let mut seed = match head.codec {
        0 if data.len() == head.raw_len => data[..data.len().min(32768)].to_vec(),
        1 => super::chunk::decompress(data, head.raw_len)?,
        _ => return Err(Error::Corrupt),
    };
    seed.truncate(32768);
    seed.shrink_to_fit();
    Ok(seed)
}

pub(super) fn first(src: &mut Src) -> Result<Vec<u8>> {
    let mut lead = [0; LEAD_IN];
    src.read_at(HEADER, &mut lead)?;
    let len = LeadIn::parse(&lead)?.len();
    if len as u64 + HEADER > src.len()? { return Err(Error::Corrupt); }
    let mut bytes = vec![0; len];
    src.read_at(HEADER, &mut bytes)?;
    dictionary(&bytes)
}

fn replace(record: &[u8], codec: u8, data: &[u8]) -> Vec<u8> {
    let mut out = record[..LEAD_IN - 5].to_vec();
    out.push(codec);
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn pack(record: &[u8], level: i32, seed: &mut Vec<u8>) -> Result<Vec<u8>> {
    let head = LeadIn::parse(record)?;
    let independent = super::chunk::pack(record, level)?;
    if seed.is_empty() {
        *seed = dictionary(record)?;
    } else if head.codec == 0 {
        let raw = record.get(LEAD_IN..head.len()).ok_or(Error::Corrupt)?;
        if let Some(data) = crate::zstd_native::compress_with_seed(raw, level, seed)? {
            if data.len() + LEAD_IN < independent.len() {
                return Ok(replace(record, SEEDED, &data));
            }
        }
    }
    Ok(independent)
}

pub(super) fn expand(record: &[u8], seed: &[u8]) -> Result<Vec<u8>> {
    let head = LeadIn::parse(record)?;
    if head.codec != SEEDED { return Err(Error::Corrupt); }
    let data = record.get(LEAD_IN..head.len()).ok_or(Error::Corrupt)?;
    let raw = decode(data, seed, head.raw_len)?;
    if raw.len() != head.raw_len { return Err(Error::Corrupt); }
    Ok(replace(record, 0, &raw))
}

#[cfg(not(target_arch = "wasm32"))]
fn decode(data: &[u8], seed: &[u8], len: usize) -> Result<Vec<u8>> {
    if zstd_safe::find_frame_compressed_size(data).map_err(|_| Error::Corrupt)? != data.len()
        || zstd_safe::get_frame_content_size(data).map_err(|_| Error::Corrupt)? != Some(len as u64)
    {
        return Err(Error::Corrupt);
    }
    let mut out = Vec::with_capacity(len);
    let mut ctx = zstd_safe::DCtx::create();
    ctx.set_parameter(zstd_safe::DParameter::WindowLogMax(crate::WINDOW_LOG_MAX)).map_err(|_| Error::Corrupt)?;
    ctx.decompress_using_dict(&mut out, data, seed).map_err(|_| Error::Corrupt)?;
    Ok(out)
}

#[cfg(target_arch = "wasm32")]
fn decode(data: &[u8], seed: &[u8], len: usize) -> Result<Vec<u8>> {
    use ruzstd::decoding::{Dictionary, StreamingDecoder};
    use std::io::Read;
    let mut reader = StreamingDecoder::new_with_max_window_size(data, 1 << crate::WINDOW_LOG_MAX)
        .map_err(|_| Error::Corrupt)?;
    let dict = Dictionary {
        id: 1, fse: Default::default(), huf: Default::default(),
        dict_content: seed.to_vec(), offset_hist: [1, 4, 8],
    };
    reader.decoder.add_dict(dict).map_err(|_| Error::Corrupt)?;
    reader.decoder.force_dict(1).map_err(|_| Error::Corrupt)?;
    let mut raw = Vec::new();
    reader.take(len as u64 + 1).read_to_end(&mut raw).map_err(|_| Error::Corrupt)?;
    Ok(raw)
}
