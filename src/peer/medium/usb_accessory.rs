//! USB through Android Open Accessory (AOA), as blocking byte streams.
//!
//! The phone is the USB device and this computer is the host, so the host does the whole
//! setup: it asks the phone if it speaks AOA, sends the identity strings, starts accessory
//! mode, waits for the phone to come back under the accessory id, claims the bulk pair, and
//! starts the session with the markers of [`accessory_sync`](super::accessory_sync).

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nusb::io::{EndpointRead, EndpointWrite};
use nusb::transfer::{Bulk, ControlIn, ControlOut, ControlType, In, Out, Recipient};
use nusb::{Device, DeviceInfo, Interface, MaybeFuture};

use crate::peer::medium::accessory_identity::{self, AccessoryIdentity};
use crate::peer::medium::accessory_sync::{self, Marker, MarkerScanner};
use crate::peer::medium::error::MediumError;
use crate::peer::medium::link::{DuplexLink, LinkKind, ShutdownHandle};

const GET_PROTOCOL: u8 = 51;
const SEND_STRING: u8 = 52;
const START: u8 = 53;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(1);
const REENUMERATION_TIMEOUT: Duration = Duration::from_secs(5);
const REENUMERATION_POLL: Duration = Duration::from_millis(100);
const ACCESSORY_INTERFACE: u8 = 0;

/// How long the phone has to open the accessory and answer. Android may first start the app
/// or ask the user which app to open.
const SESSION_START_TIMEOUT: Duration = Duration::from_secs(20);
const SYNC_RESEND_INTERVAL: Duration = Duration::from_millis(250);
/// How long the phone has to read `GO` after its `ACK`. The phone reads all the time then, so
/// this limit is not shortened by a late `ACK`.
const GO_TIMEOUT: Duration = Duration::from_secs(2);

/// Device and interface classes that are never a phone: audio, HID, printer, mass storage,
/// hub, smart card, video, audio and video, and wireless controllers such as Bluetooth
/// dongles. Such a device does not get the accessory vendor request.
const NOT_PHONE_CLASSES: [u8; 9] = [0x01, 0x03, 0x07, 0x08, 0x09, 0x0B, 0x0E, 0x10, 0xE0];

/// The phone reads and writes the accessory in 16 KiB requests, so a transfer of a few
/// requests keeps both ends busy.
const TRANSFER_LEN: usize = 64 * 1024;

/// Transfers kept queued in each direction, so the bus does not go idle between two
/// transfers.
const QUEUED_TRANSFERS: usize = 4;

/// How often a blocked read or write looks for a shutdown. A USB transfer cannot be woken in
/// another way without the endpoint.
const SHUTDOWN_POLL: Duration = Duration::from_millis(100);

/// Opens the USB link to a single attached phone, and starts a session with the CrownLink
/// app on it. Blocks for up to about 30 seconds: the phone switches to accessory mode, and
/// then the app opens the accessory.
///
/// A phone that is already in accessory mode, for example from an earlier session, is claimed
/// at once. Only devices that can be a phone get the accessory vendor request.
pub fn connect(identity: &AccessoryIdentity<'_>) -> Result<UsbAccessoryLink, MediumError> {
    connect_while(identity, || true)
}

pub(crate) fn connect_while(
    identity: &AccessoryIdentity<'_>,
    permitted: impl Fn() -> bool,
) -> Result<UsbAccessoryLink, MediumError> {
    if let Some(accessory) = find_accessory()? {
        return claim(&accessory, &permitted);
    }
    let mut phone = None;
    let mut phone_permission_denied = false;
    for candidate in nusb::list_devices().wait()?.filter(can_be_phone) {
        let device = match candidate.open().wait() {
            Ok(device) => device,
            Err(error) => {
                phone_permission_denied |= error.kind() == nusb::ErrorKind::PermissionDenied
                    && has_android_interface(&candidate);
                continue;
            }
        };
        if protocol_version(&device).is_none() {
            continue;
        }
        if phone.is_some() {
            return Err(io::Error::other("more than one Android phone is attached").into());
        }
        phone = Some((candidate, device));
    }
    if let Some((info, device)) = phone {
        check_access(&permitted)?;
        switch_to_accessory(&device, identity)?;
        drop(device);
        return claim(&wait_for_accessory(&info)?, &permitted);
    }
    if phone_permission_denied {
        return Err(MediumError::AccessoryPermissionDenied {
            rule: accessory_identity::udev_rule(),
        });
    }
    Err(MediumError::NoAccessoryCapableDevice)
}

/// A device can be a phone when one of its interfaces is not of a [`NOT_PHONE_CLASSES`]
/// class. The device class counts only when the device reports no interfaces, because a phone
/// that shares its connection over USB can report the wireless controller class.
fn can_be_phone(info: &DeviceInfo) -> bool {
    let mut interfaces = info.interfaces().peekable();
    if interfaces.peek().is_none() {
        return !NOT_PHONE_CLASSES.contains(&info.class());
    }
    interfaces.any(|interface| !NOT_PHONE_CLASSES.contains(&interface.class()))
}

/// An adb, MTP or PTP interface. A refusal to open such a device is a permission problem.
fn has_android_interface(info: &DeviceInfo) -> bool {
    info.interfaces().any(|interface| {
        accessory_identity::ANDROID_INTERFACES.contains(&(
            interface.class(),
            interface.subclass(),
            interface.protocol(),
        ))
    })
}

/// The accessory protocol version of a device, or `None` when it does not speak AOA.
fn protocol_version(device: &Device) -> Option<u16> {
    let answer = device
        .control_in(
            ControlIn {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: GET_PROTOCOL,
                value: 0,
                index: 0,
                length: 2,
            },
            CONTROL_TIMEOUT,
        )
        .wait()
        .ok()?;
    let version = u16::from_le_bytes(answer.get(..2)?.try_into().ok()?);
    (version > 0).then_some(version)
}

fn switch_to_accessory(
    device: &Device,
    identity: &AccessoryIdentity<'_>,
) -> Result<(), MediumError> {
    for (index, value) in (0_u16..).zip(identity.ordered()) {
        let mut text = Vec::with_capacity(value.len() + 1);
        text.extend_from_slice(value.as_bytes());
        text.push(0);
        control_out(device, SEND_STRING, index, &text)?;
    }
    control_out(device, START, 0, &[])
}

fn control_out(device: &Device, request: u8, index: u16, data: &[u8]) -> Result<(), MediumError> {
    device
        .control_out(
            ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request,
                value: 0,
                index,
                data,
            },
            CONTROL_TIMEOUT,
        )
        .wait()?;
    Ok(())
}

fn find_accessory() -> Result<Option<DeviceInfo>, MediumError> {
    let mut attached = nusb::list_devices()
        .wait()?
        .filter(|info| accessory_identity::is_accessory(info.vendor_id(), info.product_id()));
    let first = attached.next();
    if attached.next().is_some() {
        return Err(io::Error::other("more than one accessory is attached").into());
    }
    Ok(first)
}

fn check_access(permitted: &impl Fn() -> bool) -> io::Result<()> {
    if permitted() {
        Ok(())
    } else {
        Err(io::ErrorKind::ConnectionAborted.into())
    }
}

fn wait_for_accessory(original: &DeviceInfo) -> Result<DeviceInfo, MediumError> {
    let deadline = Instant::now() + REENUMERATION_TIMEOUT;
    loop {
        if let Some(accessory) = find_accessory()?
            && accessory.bus_id() == original.bus_id()
            && accessory.port_chain() == original.port_chain()
        {
            return Ok(accessory);
        }
        if Instant::now() >= deadline {
            return Err(MediumError::AccessoryDidNotReturn);
        }
        std::thread::sleep(REENUMERATION_POLL);
    }
}

/// Opens the accessory. The device node appears before udev gives the seat user access, so a
/// refusal is tried again for a short time before it counts.
fn open_accessory(accessory: &DeviceInfo) -> Result<Device, MediumError> {
    let deadline = Instant::now() + REENUMERATION_TIMEOUT;
    loop {
        match accessory.open().wait() {
            Ok(device) => return Ok(device),
            Err(error) if error.kind() == nusb::ErrorKind::PermissionDenied => {
                if Instant::now() >= deadline {
                    return Err(MediumError::AccessoryPermissionDenied {
                        rule: accessory_identity::udev_rule(),
                    });
                }
                std::thread::sleep(REENUMERATION_POLL);
            }
            Err(error) => return Err(MediumError::Usb(error)),
        }
    }
}

fn claim(
    accessory: &DeviceInfo,
    permitted: &impl Fn() -> bool,
) -> Result<UsbAccessoryLink, MediumError> {
    check_access(permitted)?;
    let device = open_accessory(accessory)?;
    let interface = device
        .detach_and_claim_interface(ACCESSORY_INTERFACE)
        .wait()?;
    let mut reader = interface
        .endpoint::<Bulk, In>(bulk_address(&interface, Direction::In)?)?
        .reader(TRANSFER_LEN)
        .with_num_transfers(QUEUED_TRANSFERS)
        .with_read_timeout(SHUTDOWN_POLL);
    let mut writer = interface
        .endpoint::<Bulk, Out>(bulk_address(&interface, Direction::Out)?)?
        .writer(TRANSFER_LEN)
        .with_num_transfers(QUEUED_TRANSFERS)
        .with_write_timeout(SHUTDOWN_POLL);
    start_session(&mut reader, &mut writer, permitted)?;
    Ok(UsbAccessoryLink {
        reader,
        writer,
        closed: Arc::new(AtomicBool::new(false)),
    })
}

/// Sends `SYNC` until the phone answers `ACK` with the same attempt id, then sends `GO` and
/// waits until the phone has read it. Every byte before `ACK` is from an earlier session and
/// is dropped. The phone sends nothing between `ACK` and `GO`.
fn start_session(
    reader: &mut EndpointRead<Bulk>,
    writer: &mut EndpointWrite<Bulk>,
    permitted: &impl Fn() -> bool,
) -> Result<(), MediumError> {
    let deadline = Instant::now() + SESSION_START_TIMEOUT;
    let attempt = accessory_sync::new_attempt();
    let marker = |kind| Marker { kind, attempt };
    let mut scanner = MarkerScanner::default();
    let mut received = vec![0; TRANSFER_LEN];
    while Instant::now() < deadline {
        check_access(permitted)?;
        send_marker(writer, &marker(accessory_sync::SYNC).to_bytes(), deadline)?;
        let resend_at = (Instant::now() + SYNC_RESEND_INTERVAL).min(deadline);
        while Instant::now() < resend_at {
            let count = match reader.read(&mut received) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::TimedOut => continue,
                Err(error) => return Err(error.into()),
            };
            let mut unread = received.get(..count).unwrap_or_default();
            while let Some((end, found)) = scanner.feed(unread) {
                if found == marker(accessory_sync::ACK) {
                    check_access(permitted)?;
                    let go_deadline = Instant::now() + GO_TIMEOUT;
                    send_marker(writer, &marker(accessory_sync::GO).to_bytes(), go_deadline)?;
                    return wait_until_sent(writer, go_deadline);
                }
                unread = unread.get(end..).unwrap_or_default();
            }
        }
    }
    Err(MediumError::PhoneDidNotStartSession)
}

fn send_marker(
    writer: &mut EndpointWrite<Bulk>,
    marker: &[u8],
    deadline: Instant,
) -> Result<(), MediumError> {
    let mut remaining = marker;
    while !remaining.is_empty() {
        match writer.write(remaining) {
            Ok(written) => remaining = remaining.get(written..).unwrap_or_default(),
            Err(error) => before_deadline(error, deadline)?,
        }
    }
    writer.submit_end();
    Ok(())
}

/// A transfer that is not complete when the link drops is cancelled, so `GO` must arrive
/// before the link goes to the caller.
fn wait_until_sent(writer: &mut EndpointWrite<Bulk>, deadline: Instant) -> Result<(), MediumError> {
    loop {
        match writer.flush() {
            Ok(()) => return Ok(()),
            Err(error) => before_deadline(error, deadline)?,
        }
    }
}

/// Lets a USB timeout before `deadline` try again, and turns other errors into the result.
fn before_deadline(error: io::Error, deadline: Instant) -> Result<(), MediumError> {
    match error.kind() {
        io::ErrorKind::TimedOut if Instant::now() < deadline => Ok(()),
        io::ErrorKind::TimedOut => Err(MediumError::PhoneDidNotStartSession),
        _ => Err(error.into()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    In,
    Out,
}

fn bulk_address(interface: &Interface, direction: Direction) -> Result<u8, MediumError> {
    interface
        .descriptors()
        .flat_map(|setting| setting.endpoints())
        .find(|endpoint| {
            endpoint.transfer_type() == nusb::descriptors::TransferType::Bulk
                && (endpoint.address() & 0x80 != 0) == (direction == Direction::In)
        })
        .map(|endpoint| endpoint.address())
        .ok_or(MediumError::MissingBulkEndpoint {
            direction: match direction {
                Direction::In => "in",
                Direction::Out => "out",
            },
        })
}

/// The claimed accessory interface: one bulk pair.
pub struct UsbAccessoryLink {
    reader: EndpointRead<Bulk>,
    writer: EndpointWrite<Bulk>,
    closed: Arc<AtomicBool>,
}

impl core::fmt::Debug for UsbAccessoryLink {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("UsbAccessoryLink")
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl UsbAccessoryLink {
    pub fn split(self) -> (UsbAccessoryReader, UsbAccessoryWriter, ShutdownHandle) {
        (
            UsbAccessoryReader {
                inner: self.reader,
                closed: Arc::clone(&self.closed),
            },
            UsbAccessoryWriter {
                inner: self.writer,
                closed: Arc::clone(&self.closed),
                unterminated: false,
            },
            ShutdownHandle::usb(self.closed),
        )
    }

    pub fn into_duplex(self) -> DuplexLink {
        let (reader, writer, shutdown) = self.split();
        DuplexLink {
            kind: LinkKind::UsbAccessory,
            reader: Box::new(reader),
            writer: Box::new(writer),
            shutdown,
        }
    }
}

/// The bulk in endpoint. End of file means a shutdown. An unplugged phone gives an error.
pub struct UsbAccessoryReader {
    inner: EndpointRead<Bulk>,
    closed: Arc<AtomicBool>,
}

impl core::fmt::Debug for UsbAccessoryReader {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("UsbAccessoryReader")
    }
}

impl Read for UsbAccessoryReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Ok(0);
            }
            match self.inner.read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {}
                result => return result,
            }
        }
    }
}

/// The bulk out endpoint.
///
/// Bytes wait in a transfer buffer until it is full or until `flush`. `flush` ends the
/// transfer with a short or zero-length packet, as the phone needs, and queues it. It does not
/// wait for the phone, so up to four transfers stay in flight. A write blocks while four are
/// queued, and reports a transfer that failed. [`drain`](Self::drain) waits for all of them.
pub struct UsbAccessoryWriter {
    inner: EndpointWrite<Bulk>,
    closed: Arc<AtomicBool>,
    unterminated: bool,
}

impl core::fmt::Debug for UsbAccessoryWriter {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("UsbAccessoryWriter")
    }
}

impl UsbAccessoryWriter {
    /// Sends what is buffered and waits until the phone has taken every queued byte, for
    /// example before a planned shutdown.
    pub fn drain(&mut self) -> io::Result<()> {
        self.flush()?;
        self.retry_until_shutdown(Write::flush)
    }

    /// Drain on a clean EOF, bounded by the endpoint timeout if the phone stopped reading.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        self.flush()?;
        self.inner.flush()
    }

    fn closed_error() -> io::Error {
        io::Error::new(io::ErrorKind::BrokenPipe, "the USB link is shut down")
    }

    fn retry_until_shutdown<Value>(
        &mut self,
        mut operation: impl FnMut(&mut EndpointWrite<Bulk>) -> io::Result<Value>,
    ) -> io::Result<Value> {
        loop {
            if self.closed.load(Ordering::Acquire) {
                return Err(Self::closed_error());
            }
            match operation(&mut self.inner) {
                Err(error) if error.kind() == io::ErrorKind::TimedOut => {}
                result => return result,
            }
        }
    }
}

impl Write for UsbAccessoryWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let written = self.retry_until_shutdown(|inner| inner.write(buffer))?;
        self.unterminated |= written > 0;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Self::closed_error());
        }
        if std::mem::take(&mut self.unterminated) {
            self.inner.submit_end();
        }
        Ok(())
    }
}
