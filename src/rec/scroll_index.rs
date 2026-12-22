//! In-memory references to scroll operations in the beat stream.
//! The recording stores each displacement only once.

/// One compact scrollback displacement reference pointing into `.th6`.
#[derive(Clone, Copy, Debug)]
pub struct ScrollRef {
    /// Timestamp of the beat containing the displacement.
    pub time_ns: u64,
    /// Move ordinal, or a chunk body offset with bit 31 set inside an atomic change.
    pub move_index: u32,
    /// 0 = primary screen, 1 = alternate screen.
    pub screen: u8,
    /// Top row of the scrolling region (inclusive).
    pub top: u16,
    /// Bottom row of the scrolling region (inclusive).
    pub bottom: u16,
    /// Terminal width in columns when this operation ran (pre-resize for resize markers).
    pub cols: u16,
    /// Displacement in rows (`k > 0` scrolls up, `k < 0` scrolls down).
    pub k: i32,
    /// True for a terminal operation. False for a launch marker.
    pub explicit: bool,
    /// Optional bitmask of soft-wrapped/continuation rows among the `|k|` evicted rows.
    /// A resize marker (k=0, bottom=65534) uses top and wrap_bits for the new rows and cols.
    pub wrap_bits: u64,
}

/// In-memory lookup for the operations in a single chunk.
#[derive(Default)]
pub struct ScrollIndex {
    pub entries: Vec<ScrollRef>,
}
