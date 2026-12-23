use std::io;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::event::{EventfdFlags, PollFd, PollFlags};
use rustix::io::Errno;

/// A non-blocking socket that one call to [`close`](Self::close) wakes from any thread.
///
/// A blocked `recv`, `send` or `accept` on a Bluetooth socket does not wake on `shutdown(2)`:
/// it waits for the peer to answer the disconnect, or for a link timeout. So each operation
/// waits in `poll(2)` on the socket and on an event descriptor that `close` signals.
#[derive(Debug)]
pub(crate) struct ClosableSocket {
    socket: OwnedFd,
    wake: OwnedFd,
    closed: AtomicBool,
}

impl ClosableSocket {
    pub(crate) fn new(socket: OwnedFd) -> io::Result<Self> {
        rustix::io::ioctl_fionbio(&socket, true)?;
        Ok(Self {
            socket,
            wake: rustix::event::eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?,
            closed: AtomicBool::new(false),
        })
    }

    pub(crate) const fn socket(&self) -> &OwnedFd {
        &self.socket
    }

    pub(crate) fn into_socket(self) -> OwnedFd {
        self.socket
    }

    /// Runs `operation` until it does not need to wait. `None` means that the socket is closed.
    ///
    /// A Bluetooth socket that the peer or the link dropped reports a hang-up, but `recv` can
    /// still say "try again" after the other half took the error. That gives
    /// `ConnectionReset`, so no caller waits for ever.
    pub(crate) fn retry<Value>(
        &self,
        events: PollFlags,
        mut operation: impl FnMut(&OwnedFd) -> rustix::io::Result<Value>,
    ) -> io::Result<Option<Value>> {
        let mut hung_up = false;
        let mut waited = false;
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Ok(None);
            }
            match operation(&self.socket) {
                Ok(value) => return Ok(Some(value)),
                Err(Errno::INTR) => {}
                Err(Errno::AGAIN) if hung_up => {
                    return Err(io::ErrorKind::ConnectionReset.into());
                }
                Err(Errno::AGAIN) => {
                    // Linux can report POLLOUT while the LE channel still has no credits.
                    if waited && events.contains(PollFlags::OUT) {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    hung_up = self.wait(events)?;
                    waited = true;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Waits for `events` or for `close`. True when the socket reports a hang-up or an error.
    fn wait(&self, events: PollFlags) -> io::Result<bool> {
        let mut waiting = [
            PollFd::new(&self.socket, events),
            PollFd::new(&self.wake, PollFlags::IN),
        ];
        match rustix::event::poll(&mut waiting, None) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(error.into()),
        }
        let [socket, _] = &waiting;
        Ok(socket
            .revents()
            .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL))
    }

    /// Wakes every waiting operation, makes later operations see a closed socket, and
    /// disconnects. Safe to call more than once.
    pub(crate) fn close(&self) -> io::Result<()> {
        self.closed.store(true, Ordering::Release);
        rustix::io::write(&self.wake, &1_u64.to_ne_bytes())?;
        match rustix::net::shutdown(&self.socket, rustix::net::Shutdown::Both) {
            Ok(()) | Err(Errno::NOTCONN) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
