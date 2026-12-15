//! Diff-based ANSI terminal renderer for `Frame` + `Glyphs` and VT/SGR input parser.
//!
//! Used by both interactive Format 6 streaming clients (`StreamClient`) and the
//! native Rust recording player so both render minimal, synchronized (`?2026h`)
//! ANSI updates and parse raw terminal keyboard + SGR mouse bytes into
//! transport-agnostic `InputEvent` values.

use super::super::frame::Frame;
use super::super::moves::Glyphs;
use super::super::{Cell, L_ATTR, L_BG, L_FG, L_GLYPH, L_UNDERLINE_COLOR};
use super::wire::{InputEvent, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseKind};

/// Incremental terminal screen renderer emitting minimal synchronized ANSI diffs.
#[derive(Default)]
pub struct TerminalRenderer {
    rows: u16,
    cols: u16,
    prev: Vec<Cell>,
    prev_cursor: (u16, u16),
    prev_cursor_flags: u8,
    initialized: bool,
}

impl TerminalRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&mut self) {
        self.initialized = false;
    }

    /// Appends a synchronized (`CSI ? 2026 h ... l`) ANSI diff updating the
    /// host terminal to match `frame` (or a sub-viewport / full redraw).
    pub fn render_frame(&mut self, frame: &Frame, glyphs: &Glyphs, out: &mut Vec<u8>) {
        let total = frame.cells();
        let resized = !self.initialized || self.rows != frame.rows || self.cols != frame.cols || self.prev.len() != total;
        if resized {
            self.rows = frame.rows;
            self.cols = frame.cols;
            self.prev = vec![[u32::MAX; 6]; total];
            self.initialized = true;
        }

        out.extend_from_slice(b"\x1b[?2026h");
        if resized {
            out.extend_from_slice(b"\x1b[0m\x1b[2J");
        }

        let s = usize::from(frame.active);
        let mut cur_sgr: Option<(u32, u32, u32, u32)> = None;
        let mut term_pos: Option<(u16, u16)> = None;

        for r in 0..frame.rows {
            let mut c = 0u16;
            while c < frame.cols {
                let idx = frame.index(r, c);
                let cell = frame.screens[s].cell(idx);
                let wide = ((cell[L_ATTR] >> 12) & 3) == 2 && cell[L_GLYPH] != 0;
                let unchanged = if wide && c + 1 < frame.cols {
                    self.prev[idx] == cell && self.prev[idx + 1] == frame.screens[s].cell(idx + 1)
                } else {
                    self.prev[idx] == cell
                };
                if unchanged {
                    c += if wide { 2 } else { 1 };
                    continue;
                }

                if term_pos != Some((r, c)) {
                    out.extend_from_slice(format!("\x1b[{};{}H", u32::from(r) + 1, u32::from(c) + 1).as_bytes());
                }

                let want_sgr = (cell[L_FG], cell[L_BG], cell[L_ATTR] & 0x7ff, cell[L_UNDERLINE_COLOR]);
                if cur_sgr != Some(want_sgr) {
                    emit_sgr(out, want_sgr.0, want_sgr.1, want_sgr.2, want_sgr.3);
                    cur_sgr = Some(want_sgr);
                }

                let text = glyphs.text(cell[L_GLYPH]).unwrap_or(&[]);
                if text.is_empty() {
                    out.push(b' ');
                } else {
                    out.extend_from_slice(text);
                }
                self.prev[idx] = cell;
                if wide && c + 1 < frame.cols {
                    self.prev[idx + 1] = frame.screens[s].cell(idx + 1);
                    c += 2;
                } else {
                    c += 1;
                }
                term_pos = Some((r, c));
            }
        }

        out.extend_from_slice(b"\x1b[0m");
        let vis = frame.cursor_flags & 1 != 0;
        if vis && frame.cursor.0 < frame.rows && frame.cursor.1 < frame.cols {
            let shape = match (frame.cursor_flags >> 2) & 3 {
                1 => if frame.cursor_flags & 2 != 0 { 3 } else { 4 },
                2 => if frame.cursor_flags & 2 != 0 { 5 } else { 6 },
                _ => if frame.cursor_flags & 2 != 0 { 1 } else { 2 },
            };
            if !resized && self.prev_cursor_flags == frame.cursor_flags {
                out.extend_from_slice(
                    format!("\x1b[{};{}H\x1b[?25h", u32::from(frame.cursor.0) + 1, u32::from(frame.cursor.1) + 1)
                        .as_bytes(),
                );
            } else {
                out.extend_from_slice(
                    format!(
                        "\x1b[{shape} q\x1b[{};{}H\x1b[?25h",
                        u32::from(frame.cursor.0) + 1,
                        u32::from(frame.cursor.1) + 1
                    )
                    .as_bytes(),
                );
            }
        } else {
            out.extend_from_slice(b"\x1b[?25l");
        }
        self.prev_cursor = frame.cursor;
        self.prev_cursor_flags = frame.cursor_flags;
        out.extend_from_slice(b"\x1b[?2026l");
    }
}

fn emit_sgr(out: &mut Vec<u8>, fg: u32, bg: u32, attr: u32, ul_color: u32) {
    out.extend_from_slice(b"\x1b[0");
    if attr & 1 != 0 { out.extend_from_slice(b";1"); }
    if attr & 2 != 0 { out.extend_from_slice(b";2"); }
    if attr & 4 != 0 { out.extend_from_slice(b";3"); }
    let ul = (attr >> 8) & 7;
    match ul {
        1 => out.extend_from_slice(b";4"),
        2 => out.extend_from_slice(b";21"),
        3..=5 => out.extend_from_slice(format!(";4:{ul}").as_bytes()),
        _ => {}
    }
    if attr & 8 != 0 { out.extend_from_slice(b";5"); }
    if attr & 16 != 0 { out.extend_from_slice(b";7"); }
    if attr & 32 != 0 { out.extend_from_slice(b";8"); }
    if attr & 64 != 0 { out.extend_from_slice(b";9"); }
    emit_color_param(out, 38, fg);
    emit_color_param(out, 48, bg);
    if ul != 0 && ul_color != 0 {
        emit_color_param(out, 58, ul_color);
    }
    out.push(b'm');
}

fn emit_color_param(out: &mut Vec<u8>, code: u8, val: u32) {
    match val {
        0 => {}
        1..=256 => out.extend_from_slice(format!(";{code};5;{}", val - 1).as_bytes()),
        x => {
            let rgb = x - 257;
            out.extend_from_slice(
                format!(";{code};2;{};{};{}", (rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255).as_bytes(),
            );
        }
    }
}

/// Parses raw terminal stdin bytes (UTF-8 keys, CSI cursor/function sequences,
/// SGR mouse `\x1b[<cb;cx;cyM/m`, and bracketed pastes) into `InputEvent` items.
pub fn parse_terminal_input(mut buf: &[u8]) -> Vec<InputEvent> {
    let mut events = Vec::new();
    while !buf.is_empty() {
        if let Some(rest) = buf.strip_prefix(b"\x1b[200~") {
            if let Some(end) = rest.windows(6).position(|w| w == b"\x1b[201~") {
                events.push(InputEvent::Paste(rest[..end].to_vec()));
                buf = &rest[end + 6..];
                continue;
            }
        }
        if let Some((ev, used)) = try_parse_sgr_mouse(buf) {
            events.push(InputEvent::Mouse(ev));
            buf = &buf[used..];
            continue;
        }
        if let Some((ev, used)) = try_parse_csi_or_ss3_key(buf) {
            events.push(ev);
            buf = &buf[used..];
            continue;
        }
        if buf[0] == 0x1b {
            if buf.len() >= 2 && buf[1] != b'[' && buf[1] != b'O' {
                let (ev, n) = parse_single_char(&buf[1..], true);
                events.push(ev);
                buf = &buf[1 + n..];
            } else {
                events.push(InputEvent::Key { code: KeyCode::Escape, mods: KeyModifiers::default() });
                buf = &buf[1..];
            }
            continue;
        }
        let (ev, n) = parse_single_char(buf, false);
        events.push(ev);
        buf = &buf[n..];
    }
    events
}

fn parse_single_char(buf: &[u8], alt: bool) -> (InputEvent, usize) {
    let b = buf[0];
    let mut mods = KeyModifiers { alt, ..Default::default() };
    match b {
        b'\r' | b'\n' => (InputEvent::Key { code: KeyCode::Enter, mods }, 1),
        b'\t' => (InputEvent::Key { code: KeyCode::Tab, mods }, 1),
        0x7f => (InputEvent::Key { code: KeyCode::Backspace, mods }, 1),
        0x08 => {
            mods.ctrl = true;
            (InputEvent::Key { code: KeyCode::Backspace, mods }, 1)
        }
        0x00 => {
            mods.ctrl = true;
            (InputEvent::Key { code: KeyCode::Char(' '), mods }, 1)
        }
        0x01..=0x1a => {
            mods.ctrl = true;
            let ch = (b'a' + (b - 1)) as char;
            (InputEvent::Key { code: KeyCode::Char(ch), mods }, 1)
        }
        _ => {
            let s = std::str::from_utf8(&buf[..buf.len().min(4)]);
            let ch = match s {
                Ok(valid) => valid.chars().next().unwrap_or('\u{fffd}'),
                Err(e) if e.valid_up_to() > 0 => {
                    std::str::from_utf8(&buf[..e.valid_up_to()]).unwrap().chars().next().unwrap()
                }
                _ => return (InputEvent::Raw(vec![b]), 1),
            };
            (InputEvent::Key { code: KeyCode::Char(ch), mods }, ch.len_utf8())
        }
    }
}

fn try_parse_sgr_mouse(buf: &[u8]) -> Option<(MouseEvent, usize)> {
    let rest = buf.strip_prefix(b"\x1b[<")?;
    let end_rel = rest.iter().position(|&b| b == b'M' || b == b'm')?;
    let release = rest[end_rel] == b'm';
    let body = std::str::from_utf8(&rest[..end_rel]).ok()?;
    let mut parts = body.split(';');
    let cb: u16 = parts.next()?.parse().ok()?;
    let cx: u16 = parts.next()?.parse().ok()?;
    let cy: u16 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let mods = KeyModifiers {
        shift: cb & 4 != 0,
        alt: cb & 8 != 0,
        ctrl: cb & 16 != 0,
    };
    let btn_bits = cb & 3;
    let btn = match btn_bits {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        _ => MouseButton::Right,
    };
    let kind = if cb & 64 != 0 {
        match btn_bits {
            0 => MouseKind::WheelUp,
            1 => MouseKind::WheelDown,
            2 => MouseKind::WheelLeft,
            _ => MouseKind::WheelRight,
        }
    } else if cb & 32 != 0 {
        if btn_bits == 3 { MouseKind::Move } else { MouseKind::Drag(btn) }
    } else if release {
        MouseKind::Release(btn)
    } else {
        MouseKind::Press(btn)
    };
    Some((
        MouseEvent {
            kind,
            col: cx.saturating_sub(1),
            row: cy.saturating_sub(1),
            mods,
        },
        3 + end_rel + 1,
    ))
}

fn try_parse_csi_or_ss3_key(buf: &[u8]) -> Option<(InputEvent, usize)> {
    if buf.len() >= 3 && buf[0] == 0x1b && buf[1] == b'O' {
        let code = match buf[2] {
            b'A' => KeyCode::Up,
            b'B' => KeyCode::Down,
            b'C' => KeyCode::Right,
            b'D' => KeyCode::Left,
            b'H' => KeyCode::Home,
            b'F' => KeyCode::End,
            b'P' => KeyCode::F(1),
            b'Q' => KeyCode::F(2),
            b'R' => KeyCode::F(3),
            b'S' => KeyCode::F(4),
            _ => return None,
        };
        return Some((InputEvent::Key { code, mods: KeyModifiers::default() }, 3));
    }
    let rest = buf.strip_prefix(b"\x1b[")?;
    let end = rest.iter().position(|&b| (0x40..=0x7e).contains(&b))?;
    let final_b = rest[end];
    let params = std::str::from_utf8(&rest[..end]).ok()?;
    if params.starts_with('<') || params.starts_with('?') {
        return None;
    }
    let mut nums = params.split(';').map(|s| s.parse::<u16>().unwrap_or(1));
    let n1 = nums.next().unwrap_or(1);
    let mod_p = nums.next().unwrap_or(1);
    let mods = KeyModifiers::from_bits(mod_p.saturating_sub(1) as u8);
    let code = match final_b {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'Z' => {
            return Some((
                InputEvent::Key {
                    code: KeyCode::Tab,
                    mods: KeyModifiers { shift: true, ..mods },
                },
                2 + end + 1,
            ));
        }
        b'P'..=b'S' => KeyCode::F(1 + (final_b - b'P')),
        b'~' => match n1 {
            1 | 7 => KeyCode::Home,
            2 => KeyCode::Insert,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            15 => KeyCode::F(5),
            17 => KeyCode::F(6),
            18 => KeyCode::F(7),
            19 => KeyCode::F(8),
            20 => KeyCode::F(9),
            21 => KeyCode::F(10),
            23 => KeyCode::F(11),
            24 => KeyCode::F(12),
            _ => return None,
        },
        _ => return None,
    };
    Some((InputEvent::Key { code, mods }, 2 + end + 1))
}
