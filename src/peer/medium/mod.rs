//! Native device links for llts lanes: USB through Android Open Accessory, Bluetooth RFCOMM,
//! and Bluetooth LE L2CAP channels.
//!
//! Each function that opens a link returns one physical connection as blocking byte streams
//! (`std::io::Read` and `std::io::Write`) and a [`ShutdownHandle`]. The streams carry no
//! framing and no security of their own: the lane runtime puts llts frames on them.
//!
//! - [`usb_accessory::connect`] opens the USB link (blocking). The link starts with the
//!   markers of [`accessory_sync`], which the Android side also sends.
//! - [`rfcomm::RfcommServer`] and [`rfcomm::RfcommClient`] open RFCOMM links through BlueZ
//!   (async setup, because SDP is a D-Bus call). [`rfcomm::connect_channel`] connects to a
//!   known channel (blocking).
//! - [`l2cap::connect`] and [`l2cap::L2capListener`] open LE L2CAP links (blocking).

pub mod accessory_identity;
pub mod accessory_sync;
mod bluetooth_socket;
mod closable_socket;
mod error;
pub mod l2cap;
mod link;
pub mod rfcomm;
mod socket_link;
pub mod usb_accessory;

pub use bluetooth_socket::LinkSecurity;
pub use error::MediumError;
pub use link::{DuplexLink, LinkKind, ShutdownHandle};
pub use socket_link::{SocketLink, SocketReader, SocketWriter};
pub use usb_accessory::{UsbAccessoryLink, UsbAccessoryReader, UsbAccessoryWriter};

#[cfg(test)]
mod tests;
