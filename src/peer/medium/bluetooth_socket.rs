//! Raw Bluetooth sockets: the address layouts and the socket options that `libc` does not name.

use std::io;
use std::mem::size_of;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

use bluer::{Address, AddressType};

const BTPROTO_L2CAP: libc::c_int = 0;
const BTPROTO_RFCOMM: libc::c_int = 3;
const SOL_BLUETOOTH: libc::c_int = 274;
const BT_SECURITY: libc::c_int = 4;
const BT_SNDMTU: libc::c_int = 12;
const BT_RCVMTU: libc::c_int = 13;
#[allow(clippy::cast_possible_truncation)]
pub(crate) const BLUETOOTH_FAMILY: libc::sa_family_t = libc::AF_BLUETOOTH as libc::sa_family_t;

/// The Bluetooth link security the kernel enforces before a socket connects.
///
/// llts authenticates and encrypts each lane itself, so `Low` is enough for the protocol.
/// Android refuses a connection to its secure services when the link is not encrypted:
/// use `Medium` for those, which needs a bond with the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LinkSecurity {
    Low = 1,
    Medium = 2,
    High = 3,
}

#[repr(C)]
struct BluetoothSecurityOption {
    level: u8,
    key_size: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RfcommAddress {
    family: libc::sa_family_t,
    address: [u8; 6],
    channel: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct L2capAddress {
    family: libc::sa_family_t,
    psm: u16,
    address: [u8; 6],
    channel_id: u16,
    address_type: u8,
}

/// The kernel stores an address with its least significant byte first, the reverse of the
/// text form that `bluer::Address` keeps.
pub(crate) const fn kernel_order(address: Address) -> [u8; 6] {
    let [a, b, c, d, e, f] = address.0;
    [f, e, d, c, b, a]
}

impl RfcommAddress {
    pub(crate) const fn new(address: Address, channel: u8) -> Self {
        Self {
            family: BLUETOOTH_FAMILY,
            address: kernel_order(address),
            channel,
        }
    }
}

impl L2capAddress {
    pub(crate) const fn new(address: Address, address_type: AddressType, psm: u16) -> Self {
        Self {
            family: BLUETOOTH_FAMILY,
            psm: psm.to_le(),
            address: kernel_order(address),
            channel_id: 0,
            address_type: address_type as u8,
        }
    }

    pub(crate) const fn psm(&self) -> u16 {
        u16::from_le(self.psm)
    }

    pub(crate) const fn address(&self) -> Address {
        let [a, b, c, d, e, f] = self.address;
        Address::new([f, e, d, c, b, a])
    }

    pub(crate) const fn address_type(&self) -> AddressType {
        match self.address_type {
            1 => AddressType::LePublic,
            2 => AddressType::LeRandom,
            _ => AddressType::BrEdr,
        }
    }
}

pub(crate) fn stream_socket(protocol: Protocol) -> io::Result<OwnedFd> {
    let protocol = match protocol {
        Protocol::Rfcomm => BTPROTO_RFCOMM,
        Protocol::L2cap => BTPROTO_L2CAP,
    };
    // SAFETY: socket(2) takes no pointers. A non-negative result is a new descriptor that
    // nothing else owns.
    let fd = check(unsafe {
        libc::socket(
            libc::AF_BLUETOOTH,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            protocol,
        )
    })?;
    // SAFETY: see above.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Protocol {
    Rfcomm,
    L2cap,
}

pub(crate) fn bind<Address: Copy>(socket: &impl AsFd, address: &Address) -> io::Result<()> {
    // SAFETY: the pointer and the length describe `address`, which lives for the call.
    check(unsafe {
        libc::bind(
            socket.as_fd().as_raw_fd(),
            std::ptr::from_ref(address).cast(),
            socklen::<Address>(),
        )
    })
    .map(drop)
}

/// The shortest connect timeout. A zero timeout means no limit to the kernel.
const SHORTEST_CONNECT_TIMEOUT: Duration = Duration::from_millis(1);

/// Connects, and gives up after `timeout` with `TimedOut`. The kernel uses the send timeout for
/// a Bluetooth connect, so the option is set for the call and put back after it: L2CAP also
/// uses it as the disconnect timer. After a time out the kernel keeps trying until the socket
/// closes, so drop the socket.
pub(crate) fn connect<Address: Copy>(
    socket: &impl AsFd,
    address: &Address,
    timeout: Duration,
) -> io::Result<()> {
    let send_timeout = get_option(
        socket,
        libc::SOL_SOCKET,
        libc::SO_SNDTIMEO,
        time_value(Duration::ZERO),
    )?;
    let connect_timeout = time_value(timeout.max(SHORTEST_CONNECT_TIMEOUT));
    set_option(
        socket,
        libc::SOL_SOCKET,
        libc::SO_SNDTIMEO,
        &connect_timeout,
    )?;
    // SAFETY: the pointer and the length describe `address`, which lives for the call.
    let connected = check(unsafe {
        libc::connect(
            socket.as_fd().as_raw_fd(),
            std::ptr::from_ref(address).cast(),
            socklen::<Address>(),
        )
    });
    set_option(socket, libc::SOL_SOCKET, libc::SO_SNDTIMEO, &send_timeout)?;
    match connected {
        Ok(_) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::EINPROGRESS) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the Bluetooth connection did not open in time",
        )),
        Err(error) => Err(error),
    }
}

pub(crate) fn listen(socket: &impl AsFd) -> io::Result<()> {
    // SAFETY: listen(2) takes no pointers.
    check(unsafe { libc::listen(socket.as_fd().as_raw_fd(), 4) }).map(drop)
}

type AddressCall =
    unsafe extern "C" fn(libc::c_int, *mut libc::sockaddr, *mut libc::socklen_t) -> libc::c_int;

pub(crate) fn local_address<Address: Copy>(
    socket: &impl AsFd,
    empty: Address,
) -> io::Result<Address> {
    socket_address(socket, empty, libc::getsockname)
}

pub(crate) fn peer_address<Address: Copy>(
    socket: &impl AsFd,
    empty: Address,
) -> io::Result<Address> {
    socket_address(socket, empty, libc::getpeername)
}

fn socket_address<Address: Copy>(
    socket: &impl AsFd,
    empty: Address,
    call: AddressCall,
) -> io::Result<Address> {
    let mut address = empty;
    let mut length = socklen::<Address>();
    // SAFETY: the pointer and the length describe `address`, which the kernel fills in.
    check(unsafe {
        call(
            socket.as_fd().as_raw_fd(),
            std::ptr::from_mut(&mut address).cast(),
            &mut length,
        )
    })?;
    Ok(address)
}

pub(crate) fn set_security(socket: &impl AsFd, security: LinkSecurity) -> io::Result<()> {
    let option = BluetoothSecurityOption {
        level: security as u8,
        key_size: 0,
    };
    set_option(socket, SOL_BLUETOOTH, BT_SECURITY, &option)
}

/// Asks for the largest service data unit that this end accepts on an LE channel. A larger
/// unit also gives the peer more credits, so fewer round trips stall the sender.
pub(crate) fn set_receive_mtu(socket: &impl AsFd, mtu: u16) -> io::Result<()> {
    set_option(socket, SOL_BLUETOOTH, BT_RCVMTU, &mtu)
}

/// The largest write that an LE channel takes in one call.
pub(crate) fn send_mtu(socket: &impl AsFd) -> io::Result<u16> {
    get_option(socket, SOL_BLUETOOTH, BT_SNDMTU, 0_u16)
}

fn get_option<Value: Copy>(
    socket: &impl AsFd,
    level: libc::c_int,
    name: libc::c_int,
    empty: Value,
) -> io::Result<Value> {
    let mut value = empty;
    let mut length = socklen::<Value>();
    // SAFETY: the pointer and the length describe `value`, which the kernel fills in.
    check(unsafe {
        libc::getsockopt(
            socket.as_fd().as_raw_fd(),
            level,
            name,
            std::ptr::from_mut(&mut value).cast(),
            &mut length,
        )
    })?;
    Ok(value)
}

fn set_option<Value>(
    socket: &impl AsFd,
    level: libc::c_int,
    name: libc::c_int,
    value: &Value,
) -> io::Result<()> {
    // SAFETY: the pointer and the length describe `value`, which lives for the call.
    check(unsafe {
        libc::setsockopt(
            socket.as_fd().as_raw_fd(),
            level,
            name,
            std::ptr::from_ref(value).cast(),
            socklen::<Value>(),
        )
    })
    .map(drop)
}

// `suseconds_t` is narrower than `u32` on some 32-bit targets.
#[allow(clippy::unnecessary_fallible_conversions)]
fn time_value(duration: Duration) -> libc::timeval {
    libc::timeval {
        tv_sec: libc::time_t::try_from(duration.as_secs()).unwrap_or(libc::time_t::MAX),
        tv_usec: libc::suseconds_t::try_from(duration.subsec_micros()).unwrap_or(0),
    }
}

fn socklen<Value>() -> libc::socklen_t {
    libc::socklen_t::try_from(size_of::<Value>()).unwrap_or(libc::socklen_t::MAX)
}

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}
