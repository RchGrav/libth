"""Exercise the real th rec and th attach over two PTYs and a Unix socket.

Run with python3 tests/stream_pty.py /path/to/th after cargo build --example th.
"""
import fcntl
import os
from pathlib import Path
import pty
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import tty


def child():
    tty.setraw(0)
    signal.signal(signal.SIGWINCH, lambda *_: os.write(1, b"\r\nSIZE-%dx%d" % os.get_terminal_size(0)))
    os.write(1, b"\x1b[?1006h\x1b[?1002hREADY")
    expected = "okλ".encode() + b"\x1b[<0;8;5M\x1b[<0;8;5m"
    received = b""
    while len(received) < len(expected):
        received += os.read(0, len(expected) - len(received))
    if received != expected:
        os.write(1, b"\r\nFAIL:" + received.hex().encode())
        sys.exit(1)
    os.write(1, b"\r\nKEYS-AND-MOUSE")
    if os.read(0, 1) != b"!":
        sys.exit(2)
    os.write(1, b"\r\nFINAL")
    sys.exit(7)


def run(th, tmp):
    master, slave = pty.openpty()
    sock = str(tmp / "stream.sock")
    host = subprocess.Popen(
        [th, "rec", "--stream", sock, "--size", "80x24", str(tmp / "host.th6"),
         "--", sys.executable, __file__, "--child"],
        stdin=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    client = None
    try:
        assert select.select([host.stderr], [], [], 5)[0], "recorder startup timed out"
        banner = host.stderr.readline()
        assert b"streaming live" in banner, banner
        client = subprocess.Popen(
            [th, "attach", "--save", str(tmp / "client.th6"), sock],
            stdin=slave, stdout=slave,
        )
        os.close(slave)
        transcript = bytearray()

        def wait_for(marker):
            deadline = time.monotonic() + 5
            start = len(transcript)
            while marker not in transcript[start:]:
                timeout = max(0, deadline - time.monotonic())
                if not select.select([master], [], [], timeout)[0]:
                    raise AssertionError((marker, transcript[-512:]))
                transcript.extend(os.read(master, 65536))

        wait_for(b"READY")
        tail = tmp / "host.th6.tail"
        before = tail.stat()
        # The child waits on input. Even after several beats there must be
        # no repaint, recorded bytes or timestamp changes on that idle PTY.
        assert not select.select([master], [], [], 0.5)[0], "idle output"
        after = tail.stat()
        assert (before.st_size, before.st_mtime_ns) == (after.st_size, after.st_mtime_ns)
        os.write(master, "okλ".encode() + b"\x1b[<0;8;5M\x1b[<0;8;5m")
        wait_for(b"KEYS-AND-MOUSE")
        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", 31, 99, 0, 0))
        client.send_signal(signal.SIGWINCH)
        wait_for(b"SIZE-99x31")
        os.write(master, b"!")
        wait_for(b"FINAL")
        assert client.wait(timeout=5) == 7
        assert host.wait(timeout=5) == 7
        actual = (tmp / "client.th6").read_bytes()
        assert actual == (tmp / "host.th6").read_bytes(), "archive diverged"
        print(f"PTY key, mouse, resize, idle and final seal passed. Idle tail {before.st_size} bytes. Both archives {len(actual)} bytes.")
    finally:
        for proc in (client, host):
            if proc and proc.poll() is None:
                proc.kill()
                proc.wait()
        os.close(master)


if __name__ == "__main__":
    if sys.argv[1] == "--child":
        child()
    with tempfile.TemporaryDirectory() as base:
        run(sys.argv[1], Path(base))
