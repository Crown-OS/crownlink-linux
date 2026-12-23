//! Bluetooth RFCOMM, as byte streams.
//!
//! Android finds an RFCOMM service by UUID through SDP, and BlueZ owns SDP. So the service
//! that the phone dials is a BlueZ profile, and so is the lookup of the service that the
//! phone publishes. BlueZ gives each connection to this process as a socket.

use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::time::Duration;

use bluer::rfcomm::{ConnectRequest, Profile, ProfileHandle, Role};
use bluer::{Address, Session, Uuid};
use futures_util::{FutureExt, StreamExt};

use crate::peer::medium::bluetooth_socket::{self, LinkSecurity, Protocol, RfcommAddress};
use crate::peer::medium::error::MediumError;
use crate::peer::medium::link::LinkKind;
use crate::peer::medium::socket_link::SocketLink;

/// The service this computer publishes. The phone dials it with
/// `createInsecureRfcommSocketToServiceRecord`. `MediumContract.kt` holds the same value.
pub const COMPUTER_SERVICE_UUID: Uuid = Uuid::from_u128(0x5f3c_8e1a_2b7d_4c9e_8a41_6d2f_0b7e_9c13);

/// The service the phone publishes with `listenUsingInsecureRfcommWithServiceRecord`.
pub const PHONE_SERVICE_UUID: Uuid = Uuid::from_u128(0xa8d2_4f6b_91c3_4e57_b0f8_3c6e_2d9a_7b45);

/// The channel of the computer service. Fixed so the service record can name it. fileshare
/// uses 23.
pub const COMPUTER_SERVICE_CHANNEL: u8 = 24;

const SERVICE_NAME: &str = "CrownLink";

/// Some radios buffer up to about 1 KiB in one RFCOMM frame. A larger write is still one
/// kernel call, which the kernel cuts into frames.
const MAX_WRITE_LEN: usize = 64 * 1024;

/// Connects to an RFCOMM channel that is already known, without SDP.
pub fn connect_channel(
    address: Address,
    channel: u8,
    security: LinkSecurity,
    timeout: Duration,
) -> Result<SocketLink, MediumError> {
    let socket = bluetooth_socket::stream_socket(Protocol::Rfcomm)?;
    bluetooth_socket::set_security(&socket, security)?;
    bluetooth_socket::connect(&socket, &RfcommAddress::new(address, channel), timeout)?;
    Ok(SocketLink::new(
        LinkKind::BluetoothRfcomm,
        socket,
        MAX_WRITE_LEN,
    )?)
}

/// The computer service, published over SDP while this value lives.
///
/// Keep one for the life of the daemon. Dropping it removes the service record, and BlueZ
/// stops giving new connections to this process.
#[derive(Debug)]
pub struct RfcommServer {
    profile: ProfileHandle,
}

impl RfcommServer {
    pub async fn register(session: &Session) -> Result<Self, MediumError> {
        let profile = session
            .register_profile(Profile {
                uuid: COMPUTER_SERVICE_UUID,
                name: Some(SERVICE_NAME.to_owned()),
                role: Some(Role::Server),
                channel: Some(u16::from(COMPUTER_SERVICE_CHANNEL)),
                require_authentication: Some(false),
                require_authorization: Some(false),
                auto_connect: Some(false),
                service_record: Some(service_record()),
                ..Default::default()
            })
            .await?;
        Ok(Self { profile })
    }

    /// Waits for the phone to connect. Cancel-safe: dropping the future loses no connection.
    pub async fn accept(&mut self) -> Result<(SocketLink, Address), MediumError> {
        let request = self
            .profile
            .next()
            .await
            .ok_or(MediumError::ProfileClosed)?;
        let address = request.device();
        Ok((take_socket(request)?, address))
    }
}

/// Dials the service that the phone publishes, through BlueZ.
///
/// Keep one for the life of the daemon: it registers a client profile for
/// [`PHONE_SERVICE_UUID`], and BlueZ gives the connection to that profile.
#[derive(Debug)]
pub struct RfcommClient {
    session: Session,
    profile: ProfileHandle,
}

impl RfcommClient {
    pub async fn register(session: Session) -> Result<Self, MediumError> {
        let profile = session
            .register_profile(Profile {
                uuid: PHONE_SERVICE_UUID,
                name: Some(SERVICE_NAME.to_owned()),
                role: Some(Role::Client),
                require_authentication: Some(false),
                require_authorization: Some(false),
                auto_connect: Some(false),
                ..Default::default()
            })
            .await?;
        Ok(Self { session, profile })
    }

    /// Looks up the phone service over SDP and connects to it. The phone must be known to
    /// BlueZ, for example from a bond.
    ///
    /// BlueZ uses the service list that it found when it last searched the phone. When the
    /// phone started its service later, this fails with `NotAvailable` until BlueZ searches
    /// again. A phone that dials [`RfcommServer`] does not have this problem.
    pub async fn connect(
        &mut self,
        address: Address,
        timeout: Duration,
    ) -> Result<SocketLink, MediumError> {
        // A connection of an earlier call that timed out can still wait in the stream.
        while let Some(Some(stale)) = self.profile.next().now_or_never() {
            stale.reject(bluer::rfcomm::ReqError::Rejected);
        }
        let device = self.session.default_adapter().await?.device(address)?;
        let connecting = device.connect_profile(&PHONE_SERVICE_UUID);
        tokio::pin!(connecting);
        let mut profile_connected = false;
        // BlueZ hands over the socket before ConnectProfile returns, and waits for this end to
        // take it, so both have to be awaited together.
        let next_request = async {
            loop {
                tokio::select! {
                    request = self.profile.next() => {
                        let request = request.ok_or(MediumError::ProfileClosed)?;
                        if request.device() == address {
                            return Ok::<_, MediumError>(request);
                        }
                        request.reject(bluer::rfcomm::ReqError::Rejected);
                    }
                    result = &mut connecting, if !profile_connected => {
                        result?;
                        profile_connected = true;
                    }
                }
            }
        };
        let request = tokio::time::timeout(timeout, next_request)
            .await
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
        take_socket(request)
    }
}

/// Takes the socket out of a BlueZ connection.
///
/// `bluer` wraps the socket for Tokio. A duplicate of the descriptor outlives that wrapper,
/// and the connection stays up because it still has an open descriptor.
fn take_socket(request: ConnectRequest) -> Result<SocketLink, MediumError> {
    let stream = request.accept()?;
    // SAFETY: `stream` owns the descriptor and lives until the end of this function.
    let socket: OwnedFd =
        unsafe { BorrowedFd::borrow_raw(stream.as_raw_fd()) }.try_clone_to_owned()?;
    drop(stream);
    Ok(SocketLink::new(
        LinkKind::BluetoothRfcomm,
        socket,
        MAX_WRITE_LEN,
    )?)
}

/// The SDP record of the computer service.
///
/// BlueZ does not publish a usable record for a UUID that it does not know, and Android then
/// fails with `read failed, socket might closed or timeout`. So the record names the channel.
pub(super) fn service_record() -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001">
    <sequence><uuid value="{COMPUTER_SERVICE_UUID}" /></sequence>
  </attribute>
  <attribute id="0x0004">
    <sequence>
      <sequence><uuid value="0x0100" /></sequence>
      <sequence><uuid value="0x0003" /><uint8 value="0x{COMPUTER_SERVICE_CHANNEL:02x}" /></sequence>
    </sequence>
  </attribute>
  <attribute id="0x0005">
    <sequence><uuid value="0x1002" /></sequence>
  </attribute>
  <attribute id="0x0100"><text value="{SERVICE_NAME}" /></attribute>
</record>
"#
    )
}
