# Live recording and remote control

A recorder writes the screen and input effects as terminal moves in
`THK6` chunks. An attached viewer follows these same moves as the
recording grows and may save a local copy. The optional `.runs` file
contains process lifetimes. Scrollback, search, and replay use the
screen recording.

## Try it

Build the `th` example, then run these commands in two terminals using
a private directory for the socket.

```sh
th rec --stream /path/to/session.sock host.th6 -- /bin/sh
th attach --save viewer.th6 /path/to/session.sock
```

The second terminal forwards keyboard, paste, mouse and resize input.
Use `--readonly` to watch without control. Ctrl-] detaches the viewer.
Ending the shell seals the final chunk and sends its exit status.
Only sealed chunks are saved on the receiving side. A disconnected
viewer may be missing the currently open chunk.

## Framing

A reliable byte stream may begin with the eight bytes `THSTRM06`.
Each packet contains `T6`, a tag byte, a flags byte, the little-endian
32-bit payload size, and a little-endian CRC-32C of those first eight
bytes followed by the payload. Both the transmitted and expanded sizes
are limited to 16 MiB. Flag bit 0 selects an optional Zstandard payload
prefixed with the uncompressed size as a varint. The native PTY and
Backmux compositor use uncompressed frames.

| Tag | Direction | Meaning |
| --- | --- | --- |
| 01 | Host to viewer | ServerHello provides dimensions, clock origin, capabilities and title |
| 02 | Host to viewer | Bootstrap restores the current screen, pen, glyphs, base checkpoint and tail offset |
| 03 | Host to viewer | TailDelta appends moves at an exact byte offset |
| 04 | Host to viewer | ChunkSealed supplies a complete recording chunk |
| 06 | Host to viewer | Pong answers a requested probe |
| 07 | Host to viewer | End gives the end time and exit code |
| 81 | Viewer to host | ClientHello requests a snapshot and sets the read-only flag |
| 82 | Viewer to host | Input carries keyboard, terminal bytes, paste, mouse or resize |
| 83 | Viewer to host | Ping requests a reply |

Tags are hexadecimal. Capabilities use bits 0, 1 and 2 for keys, mouse
and resize and bits 4 and 5 for compositor capture modes. Bootstrap flag
bits 0 through 3 respectively indicate a change group in progress, a
previous glyph, a full reference checkpoint and an XOR pen.

An unchanged tail emits nothing. A late viewer starts at the supplied
offset. A seal may include previously unseen final moves. The viewer
applies only the suffix of an already-followed chunk and compresses the
complete chunk locally when saving. If the chunk depends on a checkpoint
that was never received, the saved chunk starts with a full checkpoint
constructed from the bootstrap.

Run `cargo test --test rec6_stream` for framing, replay and archiving.
Run `python3 tests/stream_pty.py /path/to/th` after building the example
to exercise two PTYs, input delivery, idle behavior and final archive
equality.
