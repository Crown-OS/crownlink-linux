//! Bluetooth LE connection-oriented channels (L2CAP CoC), as byte streams.
//!
//! The peer finds a channel by its PSM. There is no service record, so the end that listens
//! sends its PSM to the other end over a lane that is already up.
//!
//! An LE connection needs a peer that sends connectable advertising, or an LE connection that
//! is already up. Give the address type that BlueZ reports for the peer
//! (`bluer::Device::address_type`): most phones use a random address.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use bluer::{Address, AddressType};
use rustix::event::PollFlags;
use rustix::net::SocketFlags;

use crate::peer::medium::bluetooth_socket::{self, L2capAddress, LinkSecurity, Protocol};
use crate::peer::medium::closable_socket::ClosableSocket;
use crate::peer::medium::error::MediumError;
use crate::peer::medium::link::{LinkKind, ShutdownHandle};
use crate::peer::medium::socket_link::SocketLink;

// Keep each service data unit small in both directions. Large units stalled
// the Android credit-based channel after the first 32 KiB on a POCO X6.
const CHANNEL_MTU: u16 = 240;

/// Connects to a channel that the phone listens on, for example from
/// `BluetoothAdapter.listenUsingInsecureL2capChannel()`.
///
/// The socket holds one dynamic LE PSM (of 128) while it is open, because the kernel takes
/// the receive MTU only from a bound socket.
pub fn connect(
    address: Address,
    address_type: AddressType,
    psm: u16,
    security: LinkSecurity,
    timeout: Duration,
) -> Result<SocketLink, MediumError> {
    let socket = le_socket(0, security)?;
    bluetooth_socket::connect(
        &socket,
        &L2capAddress::new(address, address_type, psm),
        timeout,
    )?;
    Ok(connected(socket)?)
}

/// Accepts channels from the phone, for example from `BluetoothDevice.createL2capChannel(psm)`.
#[derive(Debug)]
pub struct L2capListener {
    socket: Arc<ClosableSocket>,
    psm: u16,
}

impl L2capListener {
    /// Listens on `psm`, or on a free dynamic PSM when it is `None`. An LE PSM that a user
    /// without `CAP_NET_BIND_SERVICE` can take is in `0x80..=0xFF`.
    pub fn bind(psm: Option<u16>, security: LinkSecurity) -> Result<Self, MediumError> {
        let socket = le_socket(psm.unwrap_or(0), security)?;
        bluetooth_socket::listen(&socket)?;
        let psm = bluetooth_socket::local_address(&socket, any_le_address(0))?.psm();
        Ok(Self {
            socket: Arc::new(ClosableSocket::new(socket)?),
            psm,
        })
    }

    /// The PSM to send to the phone.
    pub const fn psm(&self) -> u16 {
        self.psm
    }

    /// Waits for the next channel, and gives the peer address and its type. A shutdown through
    /// [`shutdown_handle`](Self::shutdown_handle) makes a waiting call fail with
    /// `ConnectionAborted`.
    pub fn accept(&self) -> Result<(SocketLink, Address, AddressType), MediumError> {
        let socket = self
            .socket
            .retry(PollFlags::IN, |listener| {
                rustix::net::accept_with(listener, SocketFlags::CLOEXEC)
            })?
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::ConnectionAborted,
                    "the L2CAP listener is shut down",
                )
            })?;
        let peer = bluetooth_socket::peer_address(&socket, any_le_address(0))?;
        Ok((connected(socket)?, peer.address(), peer.address_type()))
    }

    pub fn shutdown_handle(&self) -> ShutdownHandle {
        ShutdownHandle::socket(&self.socket)
    }
}

impl AsFd for L2capListener {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.socket.socket().as_fd()
    }
}

const fn any_le_address(psm: u16) -> L2capAddress {
    L2capAddress::new(Address::any(), AddressType::LePublic, psm)
}

/// An LE socket bound to `psm`. The kernel takes the receive MTU only once the socket is bound
/// to an LE address, and refuses it before with `EINVAL`.
fn le_socket(psm: u16, security: LinkSecurity) -> std::io::Result<OwnedFd> {
    let socket = bluetooth_socket::stream_socket(Protocol::L2cap)?;
    bluetooth_socket::bind(&socket, &any_le_address(psm))?;
    bluetooth_socket::set_security(&socket, security)?;
    bluetooth_socket::set_receive_mtu(&socket, CHANNEL_MTU)?;
    Ok(socket)
}

fn connected(socket: OwnedFd) -> std::io::Result<SocketLink> {
    let send_mtu = bluetooth_socket::send_mtu(&socket)?;
    SocketLink::new(
        LinkKind::BluetoothL2cap,
        socket,
        usize::from(send_mtu.min(CHANNEL_MTU)),
    )
}
