use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use crate::peer::medium::closable_socket::ClosableSocket;

/// The physical medium under a link.
///
/// The byte values are the `llts_multipath::medium::Medium` values for the same medium, so a
/// lane runtime can map a link to its `LaneProfile` without a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LinkKind {
    UsbAccessory = 4,
    BluetoothRfcomm = 6,
    BluetoothL2cap = 7,
}

impl LinkKind {
    pub const fn medium_byte(self) -> u8 {
        self as u8
    }
}

/// Closes one physical connection, or a listener, from any thread.
///
/// A shutdown wakes a blocked read, write or accept at once on a socket, and within 100 ms on
/// USB. After it, a read gives end of file, and a write or an accept gives an error. The
/// handle does not keep the connection open: when the reader and the writer are dropped, the
/// connection closes, and a later shutdown does nothing.
#[derive(Debug, Clone)]
pub struct ShutdownHandle(Target);

#[derive(Debug, Clone)]
enum Target {
    Socket(Weak<ClosableSocket>),
    Usb(Arc<AtomicBool>),
}

impl ShutdownHandle {
    pub(crate) fn socket(socket: &Arc<ClosableSocket>) -> Self {
        Self(Target::Socket(Arc::downgrade(socket)))
    }

    pub(crate) const fn usb(closed: Arc<AtomicBool>) -> Self {
        Self(Target::Usb(closed))
    }

    pub fn shutdown(&self) -> io::Result<()> {
        match &self.0 {
            Target::Socket(socket) => socket.upgrade().map_or(Ok(()), |socket| socket.close()),
            Target::Usb(closed) => {
                closed.store(true, Ordering::Release);
                Ok(())
            }
        }
    }
}

/// One physical connection, as two blocking byte streams and a shutdown handle.
///
/// Give the reader and the writer to different threads. Call `flush` on the writer after each
/// group of frames: the USB writer holds bytes until a flush, and the socket writer does not.
/// End of file on the reader, or an error from either half, means the connection is gone.
pub struct DuplexLink {
    pub kind: LinkKind,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub shutdown: ShutdownHandle,
}

impl core::fmt::Debug for DuplexLink {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("DuplexLink")
            .field("kind", &self.kind)
            .field("shutdown", &self.shutdown)
            .finish_non_exhaustive()
    }
}
