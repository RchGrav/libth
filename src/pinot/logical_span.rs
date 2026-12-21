//! Compact `StyleSpan` wire codec (3–4 B common case) for `LOGICAL_ARENA`.

use super::color::{decode_color, encode_indexed, encode_rgb, DecodedColor};
use super::{get_varint, put_varint};
use crate::{Error, Result};

mod sm {
    pub const FG_IDX: u8 = 1 << 0;
    pub const FG_RGB: u8 = 1 << 1;
    pub const BG_IDX: u8 = 1 << 2;
    pub const BG_RGB: u8 = 1 << 3;
    pub const ATTRS_LO: u8 = 1 << 4;
    pub const EXT: u8 = 1 << 5;
}

mod ext {
    pub const ATTRS_HI: u8 = 1 << 0;
    pub const UL_IDX: u8 = 1 << 1;
    pub const UL_RGB: u8 = 1 << 2;
    pub const LINK: u8 = 1 << 3;
}

/// Compact inline style run over UTF-8 byte range `[offset .. offset + byte_len)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StyleSpan {
    pub offset: u32,
    pub byte_len: u32,
    pub fg: u32,
    pub bg: u32,
    pub attrs: u16,
    pub ul_color: u32,
    pub link_id: u32,
}

impl StyleSpan {
    #[inline]
    pub const fn is_default_style(&self) -> bool {
        self.fg == 0 && self.bg == 0 && self.attrs == 0 && self.ul_color == 0 && self.link_id == 0
    }

    #[inline]
    pub const fn same_style(&self, other: &Self) -> bool {
        self.fg == other.fg
            && self.bg == other.bg
            && self.attrs == other.attrs
            && self.ul_color == other.ul_color
            && self.link_id == other.link_id
    }

    pub fn encode_delta(&self, prev_end: u32, out: &mut Vec<u8>) {
        put_varint(out, u64::from(self.offset.saturating_sub(prev_end)));
        put_varint(out, u64::from(self.byte_len));
        let mut mask = 0u8;
        match decode_color(self.fg) {
            DecodedColor::Default => {}
            DecodedColor::Indexed(_) => mask |= sm::FG_IDX,
            DecodedColor::Rgb(..) => mask |= sm::FG_RGB,
        }
        match decode_color(self.bg) {
            DecodedColor::Default => {}
            DecodedColor::Indexed(_) => mask |= sm::BG_IDX,
            DecodedColor::Rgb(..) => mask |= sm::BG_RGB,
        }
        if (self.attrs & 0x00ff) != 0 { mask |= sm::ATTRS_LO; }
        let attrs_hi = (self.attrs >> 8) as u8;
        let has_ext = attrs_hi != 0 || self.ul_color != 0 || self.link_id != 0;
        if has_ext { mask |= sm::EXT; }
        out.push(mask);
        match decode_color(self.fg) {
            DecodedColor::Default => {}
            DecodedColor::Indexed(i) => out.push(i),
            DecodedColor::Rgb(r, g, b) => out.extend_from_slice(&[r, g, b]),
        }
        match decode_color(self.bg) {
            DecodedColor::Default => {}
            DecodedColor::Indexed(i) => out.push(i),
            DecodedColor::Rgb(r, g, b) => out.extend_from_slice(&[r, g, b]),
        }
        if (mask & sm::ATTRS_LO) != 0 { out.push((self.attrs & 0x00ff) as u8); }
        if has_ext {
            let mut ef = 0u8;
            if attrs_hi != 0 { ef |= ext::ATTRS_HI; }
            match decode_color(self.ul_color) {
                DecodedColor::Default => {}
                DecodedColor::Indexed(_) => ef |= ext::UL_IDX,
                DecodedColor::Rgb(..) => ef |= ext::UL_RGB,
            }
            if self.link_id != 0 { ef |= ext::LINK; }
            out.push(ef);
            if attrs_hi != 0 { out.push(attrs_hi); }
            match decode_color(self.ul_color) {
                DecodedColor::Default => {}
                DecodedColor::Indexed(i) => out.push(i),
                DecodedColor::Rgb(r, g, b) => out.extend_from_slice(&[r, g, b]),
            }
            if self.link_id != 0 { put_varint(out, u64::from(self.link_id)); }
        }
    }

    pub fn decode_delta(prev_end: u32, src: &[u8]) -> Result<(Self, usize)> {
        let (delta, mut off) = get_varint(src).ok_or(Error::Corrupt)?;
        let (len, n) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
        off += n;
        let mask = *src.get(off).ok_or(Error::Corrupt)?;
        off += 1;
        let mut s = Self {
            offset: prev_end.saturating_add(delta as u32),
            byte_len: len as u32,
            ..Self::default()
        };
        if (mask & sm::FG_IDX) != 0 {
            s.fg = encode_indexed(*src.get(off).ok_or(Error::Corrupt)?);
            off += 1;
        } else if (mask & sm::FG_RGB) != 0 {
            if off + 3 > src.len() { return Err(Error::Corrupt); }
            s.fg = encode_rgb(src[off], src[off + 1], src[off + 2]);
            off += 3;
        }
        if (mask & sm::BG_IDX) != 0 {
            s.bg = encode_indexed(*src.get(off).ok_or(Error::Corrupt)?);
            off += 1;
        } else if (mask & sm::BG_RGB) != 0 {
            if off + 3 > src.len() { return Err(Error::Corrupt); }
            s.bg = encode_rgb(src[off], src[off + 1], src[off + 2]);
            off += 3;
        }
        if (mask & sm::ATTRS_LO) != 0 {
            s.attrs = u16::from(*src.get(off).ok_or(Error::Corrupt)?);
            off += 1;
        }
        if (mask & sm::EXT) != 0 {
            let ef = *src.get(off).ok_or(Error::Corrupt)?;
            off += 1;
            if (ef & ext::ATTRS_HI) != 0 {
                s.attrs |= u16::from(*src.get(off).ok_or(Error::Corrupt)?) << 8;
                off += 1;
            }
            if (ef & ext::UL_IDX) != 0 {
                s.ul_color = encode_indexed(*src.get(off).ok_or(Error::Corrupt)?);
                off += 1;
            } else if (ef & ext::UL_RGB) != 0 {
                if off + 3 > src.len() { return Err(Error::Corrupt); }
                s.ul_color = encode_rgb(src[off], src[off + 1], src[off + 2]);
                off += 3;
            }
            if (ef & ext::LINK) != 0 {
                let (lid, m) = get_varint(&src[off..]).ok_or(Error::Corrupt)?;
                off += m;
                s.link_id = lid as u32;
            }
        }
        Ok((s, off))
    }
}
