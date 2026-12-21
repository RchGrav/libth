//! Zero-cost `HolderHooks` trait (Section 9).
//!
//! Standalone `pinotcord` compiles with `HolderHooks = ()` (zero overhead).
//! Backmux (Wave 7B / `BM-30`) plugs in Vault secret masking and idle-typing
//! `pty_msg` delivery through this trait without duplicating holder logic.

/// Extension points invoked by the `pinotcord` PTY holder loop.
pub trait HolderHooks {
    /// Optionally transform or mask outbound PTY bytes before VT parsing,
    /// recording, and live client broadcast.
    #[inline]
    fn filter_pty_output(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        let _ = data;
        None
    }

    /// Invoked whenever user input reaches the holder (e.g. to update idle-typing state).
    #[inline]
    fn on_user_input(&mut self, _bytes: &[u8]) {}

    /// Optionally provide queued messages to inject when the user is idle.
    #[inline]
    fn poll_queued_input(&mut self) -> Option<Vec<u8>> {
        None
    }

    /// Invoked when the child exits with status `code`.
    #[inline]
    fn on_child_exit(&mut self, _code: i32) {}
}

/// Zero-overhead standalone implementation.
impl HolderHooks for () {}
