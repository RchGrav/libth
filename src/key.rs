//! §5.2 and §5.3: a state is a sorted map, and this is its key. Ten bytes:
//! what kind of thing, which buffer, and an index.

use crate::wire::{put_u64, Reader};
use crate::Result;

pub const KIND_GLOBAL: u8 = 0;
pub const KIND_CURSOR: u8 = 1;
pub const KIND_ROW: u8 = 2;
pub const KIND_CELL: u8 = 3;
pub const KIND_PALETTE: u8 = 4;
pub const KIND_HYPERLINK: u8 = 5;

/// The indexes of the global keys (kind 0).
pub const G_DIMS: u64 = 0;
pub const G_ACTIVE: u64 = 1;
pub const G_MODES: u64 = 2;
pub const G_MOUSE: u64 = 3;
pub const G_TITLE: u64 = 4;
pub const G_COLORS: u64 = 5;

/// The field order is the sort order the spec requires: kind, then buffer,
/// then index. The derived `Ord` compares in that order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Key {
    pub kind: u8,
    pub buffer: u8,
    pub index: u64,
}

impl Key {
    pub const LEN: usize = 10;

    pub fn global(index: u64) -> Key {
        Key { kind: KIND_GLOBAL, buffer: 0, index }
    }

    pub fn cursor(buffer: u8) -> Key {
        Key { kind: KIND_CURSOR, buffer, index: 0 }
    }

    pub fn row(buffer: u8, row: u32) -> Key {
        Key { kind: KIND_ROW, buffer, index: row as u64 }
    }

    pub fn cell(buffer: u8, row: u32, col: u32) -> Key {
        Key { kind: KIND_CELL, buffer, index: ((row as u64) << 32) | col as u64 }
    }

    pub fn palette(index: u8) -> Key {
        Key { kind: KIND_PALETTE, buffer: 0, index: index as u64 }
    }

    pub fn hyperlink(id: u32) -> Key {
        Key { kind: KIND_HYPERLINK, buffer: 0, index: id as u64 }
    }

    /// The row of a row key or a cell key: the two kinds a scroll moves.
    pub fn row_of(&self) -> Option<u32> {
        match self.kind {
            KIND_ROW if self.index <= u32::MAX as u64 => Some(self.index as u32),
            KIND_CELL => Some((self.index >> 32) as u32),
            _ => None,
        }
    }

    pub fn col_of(&self) -> Option<u32> {
        (self.kind == KIND_CELL).then_some(self.index as u32)
    }

    /// The same key on another row (§6.1, how a scroll renumbers a key).
    pub fn on_row(&self, row: u32) -> Key {
        match self.kind {
            KIND_CELL => Key::cell(self.buffer, row, self.index as u32),
            _ => Key::row(self.buffer, row),
        }
    }

    pub fn put(&self, out: &mut Vec<u8>) {
        out.push(self.kind);
        out.push(self.buffer);
        put_u64(out, self.index);
    }

    pub fn get(r: &mut Reader) -> Result<Key> {
        Ok(Key { kind: r.u8()?, buffer: r.u8()?, index: r.u64()? })
    }
}
