//! Live Format 6 (`THK6`) streaming transport and input backchannel.
//!
//! Format 6 records terminal moves into an open chunk body whose new characters
//! are defined inline (`OP_DEFINE`) before use. Rather than running a separate
//! screen diff for network viewers, `StreamHost` ships the open chunk's newly
//! appended bytes (`StreamPacket::TailDelta`) and sealed 4-minute chunks
//! (`StreamPacket::ChunkSealed`) over any byte or message transport.
//!
//! Late joiners receive one `StreamPacket::Bootstrap` packet containing the
//! current 6-layer `Frame`, code page, pen state, and reference keyframe, then
//! consume the same incremental `TailDelta` stream as every other subscriber.
//!
//! In the reverse direction, `InputEvent` carries keyboard, SGR mouse, paste,
//! and resize control back to the host PTY or compositor without tying either
//! side to a specific socket or terminal protocol.

pub mod client;
pub mod host;
pub mod mouse_link;
pub mod render;
pub mod wire;

pub use client::StreamClient;
pub use host::{StreamHost, Subscriber};
pub use mouse_link::MouseLink;
pub use render::{parse_terminal_input, TerminalRenderer};
pub use wire::{
    decode_packet, encode_packet, read_packet, write_packet, Bootstrap, ClientHello, InputEvent,
    KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseKind, ServerHello, StreamPacket,
    CAP_COMPOSITOR, CAP_COMPOSITOR_NO_FX, CAP_INPUT_KEYS, CAP_INPUT_MOUSE, CAP_LOGICAL_THST,
    CAP_RESIZE, STREAM_MAGIC,
};
