//! A partial nonblocking write must leave the rest of the packet queued.
//! Bound slow subscribers independently, and flush on socket readiness.

use std::collections::VecDeque;
use std::io::{self, ErrorKind};
use std::time::Instant;
use th::rec::stream::{encode_packet, StreamPacket};

pub trait Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize>;
    fn fd(&self) -> i32;
}

#[derive(Default)]
pub struct Queue(VecDeque<u8>);

impl Queue {
    pub fn interest(&self) -> i16 {
        if self.0.is_empty() {
            libc::POLLIN
        } else {
            libc::POLLIN | libc::POLLOUT
        }
    }

    pub fn flush(&mut self, socket: &mut impl Socket) -> Result<(), String> {
        while !self.0.is_empty() {
            match socket.write(self.0.as_slices().0) {
                Ok(0) => return Err("stream write closed".into()),
                Ok(n) => {
                    self.0.drain(..n);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(())
    }

    pub fn send(&mut self, socket: &mut impl Socket, packet: &StreamPacket) -> Result<(), String> {
        let bytes = encode_packet(packet, None).map_err(|e| format!("stream packet: {e:?}"))?;
        if self.0.len() + bytes.len() > 32 * 1024 * 1024 {
            return Err("stream peer stopped reading".into());
        }
        self.0.extend(bytes);
        self.flush(socket)
    }

    pub fn greet(&mut self, socket: &mut impl Socket, hello: &StreamPacket) -> Result<(), String> {
        self.0.extend(th::rec::stream::STREAM_MAGIC);
        self.send(socket, hello)
    }

    pub fn finish(&mut self, socket: &mut impl Socket, deadline: Instant) -> Result<(), String> {
        while !self.0.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("stream peer timed out".into());
            }
            let fd = libc::pollfd {
                fd: socket.fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            super::winch::wait(&mut [fd], left.as_millis() as i32 + 1)?;
            self.flush(socket)?;
        }
        Ok(())
    }
}
