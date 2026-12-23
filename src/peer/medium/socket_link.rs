use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;

use rustix::event::PollFlags;
use rustix::net::{RecvFlags, SendFlags};

use crate::peer::medium::closable_socket::ClosableSocket;
use crate::peer::medium::link::{DuplexLink, LinkKind, ShutdownHandle};

/// A connected Bluetooth socket.
///
/// Use [`split`](Self::split) for a reader thread and a writer thread, or
/// [`into_owned_fd`](Self::into_owned_fd) to put the socket in an event loop of your own.
#[derive(Debug)]
pub struct SocketLink {
    kind: LinkKind,
    socket: ClosableSocket,
    max_write_len: usize,
}

impl SocketLink {
    /// `max_write_len` is the largest write the socket accepts in one call. An L2CAP channel
    /// refuses a write longer than its send MTU.
    pub(crate) fn new(kind: LinkKind, socket: OwnedFd, max_write_len: usize) -> io::Result<Self> {
        Ok(Self {
            kind,
            socket: ClosableSocket::new(socket)?,
            max_write_len: max_write_len.max(1),
        })
    }

    pub const fn kind(&self) -> LinkKind {
        self.kind
    }

    pub const fn max_write_len(&self) -> usize {
        self.max_write_len
    }

    /// The socket, in non-blocking mode, for an event loop such as `tokio::io::unix::AsyncFd`.
    /// A write longer than [`max_write_len`](Self::max_write_len) fails with `EMSGSIZE` on an
    /// L2CAP channel. `shutdown(2)` does not wake a blocked call on a Bluetooth socket, so to
    /// stop, cancel the wait in the event loop first and then drop the descriptor.
    pub fn into_owned_fd(self) -> OwnedFd {
        self.socket.into_socket()
    }

    pub fn split(self) -> (SocketReader, SocketWriter, ShutdownHandle) {
        let socket = Arc::new(self.socket);
        let shutdown = ShutdownHandle::socket(&socket);
        (
            SocketReader {
                socket: Arc::clone(&socket),
            },
            SocketWriter {
                socket,
                max_write_len: self.max_write_len,
            },
            shutdown,
        )
    }

    pub fn into_duplex(self) -> DuplexLink {
        let kind = self.kind;
        let (reader, writer, shutdown) = self.split();
        DuplexLink {
            kind,
            reader: Box::new(reader),
            writer: Box::new(writer),
            shutdown,
        }
    }
}

impl AsFd for SocketLink {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.socket().as_fd()
    }
}

/// The receiving half. End of file means a shutdown or the peer closed the connection. A radio
/// link that drops gives an error such as `ECONNRESET` or `ETIMEDOUT` instead.
#[derive(Debug)]
pub struct SocketReader {
    socket: Arc<ClosableSocket>,
}

impl Read for SocketReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let received = self.socket.retry(PollFlags::IN, |socket| {
            rustix::net::recv(socket, &mut *buffer, RecvFlags::DONTWAIT)
        })?;
        Ok(received.map_or(0, |(count, _)| count))
    }
}

/// The sending half. A write returns once the kernel holds the bytes, so `flush` does nothing.
/// A write waits while an L2CAP channel has no credits or the socket buffer is full.
#[derive(Debug)]
pub struct SocketWriter {
    socket: Arc<ClosableSocket>,
    max_write_len: usize,
}

impl Write for SocketWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let chunk = buffer.get(..self.max_write_len).unwrap_or(buffer);
        self.socket
            .retry(PollFlags::OUT, |socket| {
                rustix::net::send(socket, chunk, SendFlags::DONTWAIT | SendFlags::NOSIGNAL)
            })?
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "the link is shut down"))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
