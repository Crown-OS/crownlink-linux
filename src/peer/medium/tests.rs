#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::io::{ErrorKind, Read, Write};
use std::mem::size_of;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::thread;
use std::time::Duration;

use bluer::{Address, AddressType};
use rustix::net::{AddressFamily, SocketFlags, SocketType};

use super::accessory_identity::{self, CROWNLINK_ACCESSORY};
use super::accessory_sync::{self, Marker, MarkerScanner};
use super::bluetooth_socket::{kernel_order, L2capAddress, RfcommAddress, BLUETOOTH_FAMILY};
use super::closable_socket::ClosableSocket;
use super::{l2cap, rfcomm, LinkKind, LinkSecurity, SocketLink};

const ANDROID_PROJECT: &str = "../crownlink-android/app/src/main";

fn socket_pair(max_write_len: usize) -> (SocketLink, OwnedFd) {
    let (local, remote) = rustix::net::socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    (
        SocketLink::new(LinkKind::BluetoothRfcomm, local, max_write_len).unwrap(),
        remote,
    )
}

fn read_all(socket: &OwnedFd) -> Vec<u8> {
    let mut received = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let (count, _) =
            rustix::net::recv(socket, &mut buffer, rustix::net::RecvFlags::empty()).unwrap();
        if count == 0 {
            return received;
        }
        received.extend_from_slice(&buffer[..count]);
    }
}

#[test]
fn the_halves_of_a_socket_link_carry_bytes_both_ways() {
    let (link, remote) = socket_pair(1 << 16);
    let (mut reader, mut writer, _shutdown) = link.split();

    writer.write_all(b"to the phone").unwrap();
    writer.flush().unwrap();
    let mut received = [0_u8; 12];
    rustix::io::read(&remote, &mut received).unwrap();
    assert_eq!(&received, b"to the phone");

    rustix::io::write(&remote, b"to the computer").unwrap();
    let mut received = [0_u8; 15];
    reader.read_exact(&mut received).unwrap();
    assert_eq!(&received, b"to the computer");
}

/// An LE channel refuses a write longer than its send MTU with `EMSGSIZE`, so the writer
/// never offers more than that.
#[test]
fn a_socket_writer_never_writes_more_than_the_send_mtu() {
    let (link, remote) = socket_pair(23);
    let (_reader, mut writer, _shutdown) = link.split();
    let frame: Vec<u8> = (0..=255).collect();

    assert_eq!(writer.write(&frame).unwrap(), 23);
    writer.write_all(&frame[23..]).unwrap();
    drop(writer);
    drop(_reader);

    assert_eq!(read_all(&remote), frame);
}

#[test]
fn a_shutdown_wakes_a_blocked_reader_with_end_of_file_and_fails_the_writer() {
    let (link, _remote) = socket_pair(1 << 16);
    let (mut reader, mut writer, shutdown) = link.split();

    let blocked = thread::spawn(move || reader.read(&mut [0_u8; 64]));
    thread::sleep(Duration::from_millis(50));
    shutdown.shutdown().unwrap();

    assert_eq!(blocked.join().unwrap().unwrap(), 0);
    assert_eq!(
        writer.write(b"late").unwrap_err().kind(),
        ErrorKind::BrokenPipe
    );
    shutdown.shutdown().unwrap();
}

/// A writer waits while the socket buffer is full, as it does while an L2CAP channel has no
/// credits. A shutdown must wake it.
#[test]
fn a_shutdown_wakes_a_writer_that_waits_for_buffer_space() {
    let (link, _remote) = socket_pair(1 << 16);
    let (_reader, mut writer, shutdown) = link.split();

    let blocked = thread::spawn(move || {
        let block = vec![0_u8; 1 << 16];
        loop {
            if let Err(error) = writer.write_all(&block) {
                return error.kind();
            }
        }
    });
    thread::sleep(Duration::from_millis(100));
    shutdown.shutdown().unwrap();

    assert_eq!(blocked.join().unwrap(), ErrorKind::BrokenPipe);
}

/// Needs the Bluetooth socket family in the kernel, and no adapter. The kernel refuses the
/// receive MTU on a socket that is not bound to an LE address, so this also checks the order of
/// the socket setup.
#[test]
fn an_l2cap_listener_binds_a_dynamic_psm_and_a_shutdown_wakes_accept() {
    let listener = match l2cap::L2capListener::bind(None, LinkSecurity::Low) {
        Ok(listener) => listener,
        Err(super::MediumError::Io(error)) if error.raw_os_error() == Some(libc::EAFNOSUPPORT) => {
            eprintln!("skipping: this kernel has no Bluetooth sockets");
            return;
        }
        Err(error) => panic!("bind failed: {error}"),
    };
    assert!(
        (0x80..=0xFF).contains(&listener.psm()),
        "PSM {:#x}",
        listener.psm()
    );

    let shutdown = listener.shutdown_handle();
    let waiting = thread::spawn(move || listener.accept().map(drop));
    thread::sleep(Duration::from_millis(50));
    shutdown.shutdown().unwrap();

    match waiting.join().unwrap() {
        Err(super::MediumError::Io(error)) => {
            assert_eq!(error.kind(), ErrorKind::ConnectionAborted)
        }
        other => panic!("accept gave {other:?}"),
    }
}

#[test]
fn a_marker_is_found_across_pieces_and_after_a_false_start() {
    let attempt = *b"0123456789abcdef";
    let acknowledgement = Marker {
        kind: accessory_sync::ACK,
        attempt,
    };
    let mut scanner = MarkerScanner::default();
    assert_eq!(scanner.feed(b"old bytes CrownLink-AOA"), None);
    assert_eq!(scanner.feed(b" CrownLink-AOA-A2012345"), None);
    assert_eq!(scanner.feed(b"6789abcdefrest"), Some((10, acknowledgement)));

    let mut stream = b"CC".to_vec();
    stream.extend_from_slice(&acknowledgement.to_bytes());
    stream.extend_from_slice(&acknowledgement.to_bytes());
    assert_eq!(scanner.feed(&stream), Some((34, acknowledgement)));
    assert_eq!(scanner.feed(&stream[34..]), Some((32, acknowledgement)));
}

/// A marker of an older protocol, or a head with a broken tail, must not swallow the start of
/// the next real marker.
#[test]
fn a_marker_with_an_unknown_tail_is_dropped() {
    let acknowledgement = Marker {
        kind: accessory_sync::ACK,
        attempt: *b"0123456789abcdef",
    };
    let mut stream = b"CrownLink-AOA-A1CrownLink-AOA-A2XYZ".to_vec();
    stream.extend_from_slice(&acknowledgement.to_bytes());
    let mut scanner = MarkerScanner::default();
    assert_eq!(scanner.feed(&stream), Some((stream.len(), acknowledgement)));
}

/// The scanner starts a failed match again only at the current byte, which is right only when
/// the first byte of the marker head is not in the rest of a marker.
#[test]
fn the_marker_head_does_not_repeat_its_first_byte() {
    let marker = Marker {
        kind: accessory_sync::SYNC,
        attempt: accessory_sync::new_attempt(),
    }
    .to_bytes();
    assert_eq!(marker.len(), accessory_sync::MARKER_LEN);
    assert!(!marker[1..].contains(&accessory_sync::MARKER_HEAD[0]));
    for kind in [accessory_sync::ACK, accessory_sync::GO] {
        assert!(!kind.contains(&accessory_sync::MARKER_HEAD[0]));
        assert_ne!(kind, accessory_sync::SYNC);
    }
    assert_ne!(accessory_sync::ACK, accessory_sync::GO);
}

#[test]
fn each_attempt_has_a_new_hexadecimal_id() {
    let first = accessory_sync::new_attempt();
    let second = accessory_sync::new_attempt();
    assert_ne!(first, second);
    assert!(first
        .iter()
        .all(|digit| digit.is_ascii_digit() || (b'a'..=b'f').contains(digit)));
}

/// A peer that dropped the link leaves a Bluetooth socket that reports a hang-up while `recv`
/// still says "try again". The wait must end.
#[test]
fn a_hang_up_ends_a_wait_that_cannot_complete() {
    let never_connected =
        rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
    let socket = ClosableSocket::new(never_connected).unwrap();
    let result = socket.retry(rustix::event::PollFlags::IN, |_| {
        Err::<(), _>(rustix::io::Errno::AGAIN)
    });
    assert_eq!(result.unwrap_err().kind(), ErrorKind::ConnectionReset);
}

/// The handle must not keep the connection open: a lane runtime keeps handles in places that
/// outlive the lane.
#[test]
fn dropping_both_halves_closes_the_connection_while_a_handle_lives() {
    let (link, remote) = socket_pair(1 << 16);
    let (reader, writer, shutdown) = link.split();
    drop(reader);
    drop(writer);

    assert!(read_all(&remote).is_empty());
    shutdown.shutdown().unwrap();
}

#[test]
fn a_duplex_link_names_its_medium() {
    let (link, _remote) = socket_pair(1 << 16);
    let duplex = link.into_duplex();
    assert_eq!(duplex.kind, LinkKind::BluetoothRfcomm);
    assert_eq!(duplex.kind.medium_byte(), 6);
    assert_eq!(LinkKind::UsbAccessory.medium_byte(), 4);
    assert_eq!(LinkKind::BluetoothL2cap.medium_byte(), 7);
}

/// The layouts of `struct sockaddr_rc` and `struct sockaddr_l2` in `<bluetooth/*.h>`.
#[test]
fn bluetooth_addresses_have_the_kernel_layout() {
    assert_eq!(size_of::<RfcommAddress>(), 10);
    assert_eq!(size_of::<L2capAddress>(), 14);

    let address = Address::new([0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
    assert_eq!(kernel_order(address), [0x66, 0x55, 0x44, 0x33, 0x22, 0x11]);

    let l2cap = L2capAddress::new(address, AddressType::LeRandom, 0x0081);
    assert_eq!(l2cap.psm(), 0x0081);
    // SAFETY: `L2capAddress` is `repr(C)`, and its first 13 bytes are fields with no padding.
    let bytes = unsafe { std::slice::from_raw_parts(std::ptr::from_ref(&l2cap).cast::<u8>(), 13) };
    assert_eq!(&bytes[..2], &BLUETOOTH_FAMILY.to_ne_bytes());
    assert_eq!(&bytes[2..4], &[0x81, 0x00]);
    assert_eq!(&bytes[4..10], &[0x66, 0x55, 0x44, 0x33, 0x22, 0x11]);
    assert_eq!(bytes[12], 2);
}

#[test]
fn the_rfcomm_service_record_names_the_uuid_and_the_channel() {
    let record = rfcomm::service_record();
    assert!(record.contains(&rfcomm::COMPUTER_SERVICE_UUID.to_string()));
    assert!(record.contains(r#"<uint8 value="0x18" />"#));
}

#[test]
fn an_accessory_is_known_with_or_without_adb() {
    use accessory_identity::{
        ACCESSORY_PRODUCT_ID, ACCESSORY_VENDOR_ID, ACCESSORY_WITH_ADB_PRODUCT_ID,
    };
    assert!(accessory_identity::is_accessory(
        ACCESSORY_VENDOR_ID,
        ACCESSORY_PRODUCT_ID
    ));
    assert!(accessory_identity::is_accessory(
        ACCESSORY_VENDOR_ID,
        ACCESSORY_WITH_ADB_PRODUCT_ID
    ));
    assert!(!accessory_identity::is_accessory(
        0x1234,
        ACCESSORY_PRODUCT_ID
    ));
    let rule = accessory_identity::udev_rule();
    assert!(rule.contains("18d1") && rule.contains("2d00") && rule.contains("2d01"));
    assert!(rule.contains("*:ff4201:*") && rule.contains("*:060101:*"));
}

#[test]
fn the_accessory_strings_are_in_protocol_order() {
    assert_eq!(
        CROWNLINK_ACCESSORY.ordered(),
        [
            "CrownOS",
            "CrownLink",
            "CrownLink device link",
            "1",
            "https://crownos.io/crownlink",
            "crownlink"
        ]
    );
}

fn android_file(relative: &str) -> Option<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(ANDROID_PROJECT)
        .join(relative);
    let text = std::fs::read_to_string(&path).ok();
    if text.is_none() {
        eprintln!("skipping: {} is not here", path.display());
    }
    text
}

/// An attribute of the `<usb-accessory>` element. The `<?xml?>` prolog also has a `version`.
fn accessory_attribute<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let element = xml.get(xml.find("<usb-accessory")?..)?;
    let element = element.get(..element.find('>')?)?;
    let needle = format!(" {name}=\"");
    let rest = element.get(element.find(&needle)? + needle.len()..)?;
    rest.get(..rest.find('"')?)
}

/// When the filter and the strings differ, the phone switches to accessory mode and nothing
/// starts, with no error on either end.
#[test]
fn the_android_accessory_filter_matches_the_strings_this_host_sends() {
    let Some(filter) = android_file("res/xml/crownlink_accessory_filter.xml") else {
        return;
    };
    assert_eq!(
        accessory_attribute(&filter, "manufacturer"),
        Some(CROWNLINK_ACCESSORY.manufacturer)
    );
    assert_eq!(
        accessory_attribute(&filter, "model"),
        Some(CROWNLINK_ACCESSORY.model)
    );
    assert_eq!(
        accessory_attribute(&filter, "version"),
        Some(CROWNLINK_ACCESSORY.version)
    );
}

#[test]
fn the_android_contract_has_the_same_service_uuids_and_accessory_strings() {
    let Some(contract) = android_file("java/com/crownos/link/medium/MediumContract.kt") else {
        return;
    };
    for expected in [
        rfcomm::COMPUTER_SERVICE_UUID.to_string(),
        rfcomm::PHONE_SERVICE_UUID.to_string(),
        format!("\"{}\"", CROWNLINK_ACCESSORY.manufacturer),
        format!("\"{}\"", CROWNLINK_ACCESSORY.model),
        format!("\"{}\"", CROWNLINK_ACCESSORY.version),
    ] {
        assert!(
            contract.contains(&expected),
            "MediumContract.kt does not have {expected}"
        );
    }
    let Some(sync) = android_file("java/com/crownos/link/medium/AccessorySync.kt") else {
        return;
    };
    for part in [
        &accessory_sync::MARKER_HEAD[..],
        &accessory_sync::SYNC,
        &accessory_sync::ACK,
        &accessory_sync::GO,
    ] {
        let expected = format!("\"{}\"", String::from_utf8_lossy(part));
        assert!(
            sync.contains(&expected),
            "AccessorySync.kt does not have {expected}"
        );
    }
    assert!(
        sync.contains(&format!("ATTEMPT_LENGTH = {}", accessory_sync::ATTEMPT_LEN)),
        "AccessorySync.kt has another attempt id length"
    );
}

#[test]
fn a_writable_socket_without_credits_backs_off_before_retrying() -> std::io::Result<()> {
    let (local, _remote) = rustix::net::socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    let socket = ClosableSocket::new(local)?;
    let mut attempts = 0;
    let start = std::time::Instant::now();
    let result = socket.retry(rustix::event::PollFlags::OUT, |_| {
        attempts += 1;
        if attempts < 4 {
            Err(rustix::io::Errno::AGAIN)
        } else {
            Ok(7)
        }
    })?;
    assert_eq!(result, Some(7));
    assert!(start.elapsed() >= Duration::from_millis(4));
    Ok(())
}
