//! Terminal mode bitflags and zero-RTT local VT query responses (Section 8.2 & 8.6).

/// Mode bits packed into `DN_WELCOME.term_modes: u16`.
pub mod mode {
    pub const DECCKM: u16 = 1 << 0; // ?1 application cursor keys
    pub const DECKPAM: u16 = 1 << 1; // application keypad mode
    pub const BRACKETED_PASTE: u16 = 1 << 2; // ?2004
    pub const MOUSE_1000: u16 = 1 << 3; // button press/release
    pub const MOUSE_1002: u16 = 1 << 4; // button-event tracking (drag)
    pub const MOUSE_1003: u16 = 1 << 5; // any-event tracking (hover)
    pub const MOUSE_SGR_1006: u16 = 1 << 6; // SGR decimal mouse format
    pub const FOCUS_1004: u16 = 1 << 7; // focus in/out reports
    pub const ALT_SCREEN: u16 = 1 << 8; // ?1049 / ?47 / ?1047
    pub const KITTY_KBD: u16 = 1 << 9; // CSI > flags u active
    pub const SYNC_UPDATE: u16 = 1 << 10; // ?2026 synchronized update
    pub const AUTOWRAP: u16 = 1 << 11; // ?7
    pub const ORIGIN: u16 = 1 << 12; // ?6
}

/// Return true only if a compact `rec.mouse_mode` byte requests tracking (`?1000`/`?1002`/`?1003`).
/// `?1006` (bit 3, `0x08`) selects SGR coordinate encoding only and MUST NOT enable reporting alone.
#[inline]
pub const fn mouse_mode_reports(mouse_mode: u8) -> bool {
    (mouse_mode & 0x07) != 0
}

/// Live terminal modes tracked by `PinotVt` and queried at input-encode time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VtModes {
    pub bits: u16,
    pub modify_other_keys: u8,
    pub kitty_flags: u8,
    /// Configured default foreground/background RGB for OSC 10 / 11 queries.
    pub default_fg_rgb: (u8, u8, u8),
    pub default_bg_rgb: (u8, u8, u8),
    pub title: String,
    pub cwd_uri: String,
    pub pending_bell: bool,
    pub pending_osc52: Option<Vec<u8>>,
}

impl Default for VtModes {
    fn default() -> Self {
        Self {
            bits: mode::AUTOWRAP,
            modify_other_keys: 0,
            kitty_flags: 0,
            default_fg_rgb: (0xe5, 0xe7, 0xeb),
            default_bg_rgb: (0x0b, 0x0f, 0x17),
            title: String::new(),
            cwd_uri: String::new(),
            pending_bell: false,
            pending_osc52: None,
        }
    }
}

impl VtModes {
    #[inline]
    pub fn has(&self, flag: u16) -> bool {
        (self.bits & flag) != 0
    }

    #[inline]
    pub fn set(&mut self, flag: u16, on: bool) {
        if on {
            self.bits |= flag;
        } else {
            self.bits &= !flag;
        }
    }

    /// Any mouse tracking mode active (`?1000` / `?1002` / `?1003`).
    #[inline]
    pub fn mouse_reporting(&self) -> bool {
        (self.bits & (mode::MOUSE_1000 | mode::MOUSE_1002 | mode::MOUSE_1003)) != 0
    }

    /// Compact 1-byte mouse mode summary for `ExtraMeta`.
    pub fn mouse_mode_byte(&self) -> u8 {
        let mut m = 0u8;
        if self.has(mode::MOUSE_1000) { m |= 1; }
        if self.has(mode::MOUSE_1002) { m |= 2; }
        if self.has(mode::MOUSE_1003) { m |= 4; }
        if self.has(mode::MOUSE_SGR_1006) { m |= 8; }
        m
    }

    /// Build a zero-RTT local `DECRPM` reply (`CSI ? Ps ; Pm $ y`).
    /// Pm: 0=not recognized, 1=set, 2=reset.
    pub fn decrqm_reply(&self, param: u16, cursor_visible: bool) -> Vec<u8> {
        let pm = match param {
            1 => if self.has(mode::DECCKM) { 1 } else { 2 },
            6 => if self.has(mode::ORIGIN) { 1 } else { 2 },
            7 => if self.has(mode::AUTOWRAP) { 1 } else { 2 },
            25 => if cursor_visible { 1 } else { 2 },
            47 | 1047 | 1049 => if self.has(mode::ALT_SCREEN) { 1 } else { 2 },
            1000 => if self.has(mode::MOUSE_1000) { 1 } else { 2 },
            1002 => if self.has(mode::MOUSE_1002) { 1 } else { 2 },
            1003 => if self.has(mode::MOUSE_1003) { 1 } else { 2 },
            1004 => if self.has(mode::FOCUS_1004) { 1 } else { 2 },
            1006 => if self.has(mode::MOUSE_SGR_1006) { 1 } else { 2 },
            2004 => if self.has(mode::BRACKETED_PASTE) { 1 } else { 2 },
            2026 => if self.has(mode::SYNC_UPDATE) { 1 } else { 2 },
            _ => 0,
        };
        format!("\x1b[?{param};{pm}$y").into_bytes()
    }

    /// Build an `OSC 10` or `OSC 11` RGB color query reply (`rgb:rrrr/gggg/bbbb`).
    pub fn osc_color_reply(&self, code: u8, bg: bool) -> Vec<u8> {
        let (r, g, b) = if bg { self.default_bg_rgb } else { self.default_fg_rgb };
        format!(
            "\x1b]{code};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\"
        )
        .into_bytes()
    }
}

/// Format zero-RTT `DSR` status OK (`CSI 0 n`).
pub fn dsr_ok_reply() -> Vec<u8> {
    b"\x1b[0n".to_vec()
}

/// Format zero-RTT `CPR` cursor position report (`CSI row ; col R`, 1-based).
pub fn cpr_reply(row: u16, col: u16) -> Vec<u8> {
    format!("\x1b[{};{}R", row.saturating_add(1), col.saturating_add(1)).into_bytes()
}

/// Format zero-RTT `DA1` primary device attributes (VT220 + ANSI color).
pub fn da1_reply() -> Vec<u8> {
    b"\x1b[?62;22c".to_vec()
}

/// Format zero-RTT `DA2` secondary device attributes.
pub fn da2_reply() -> Vec<u8> {
    b"\x1b[>1;10;0c".to_vec()
}
