//! Bridge platform links to the file runtime without blocking the peer loop.

mod bluetooth;

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

use bluer::Address;
use llts_node::multipath::{medium::LaneProfile, FileService};
use llts_node::Node;
use llts_signaling::device::{DeviceClass, DeviceId, Feature};

use crate::peer::medium::{accessory_identity::CROWNLINK_ACCESSORY, usb_accessory, DuplexLink};

const TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Copy)]
enum Target {
    Usb,
    Rfcomm(Address),
    L2cap,
}

impl Target {
    const fn profile(self) -> LaneProfile {
        match self {
            Self::Usb => LaneProfile::USB_ACCESSORY,
            Self::Rfcomm(_) => LaneProfile::BLUETOOTH_RFCOMM,
            Self::L2cap => LaneProfile::BLUETOOTH_L2CAP,
        }
    }
}

struct Adapter {
    target: Target,
    next_attempt: Instant,
    bluetooth: Option<tokio::sync::mpsc::Sender<bluetooth::Attempt>>,
    pending: Option<(DeviceId, Receiver<UnixStream>)>,
    attached: bool,
    permitted: Arc<AtomicBool>,
}

impl Drop for Adapter {
    fn drop(&mut self) {
        self.permitted.store(false, Ordering::Release);
    }
}

impl Adapter {
    fn dial(
        &mut self,
        address: Address,
        psm: Option<u16>,
        ready: SyncSender<UnixStream>,
    ) -> io::Result<()> {
        if self
            .bluetooth
            .as_ref()
            .is_none_or(tokio::sync::mpsc::Sender::is_closed)
        {
            self.bluetooth = Some(bluetooth::start()?);
        }
        if let Some(client) = &self.bluetooth {
            client
                .try_send(bluetooth::Attempt {
                    address,
                    ready,
                    psm,
                })
                .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
        }

        Ok(())
    }

    fn start(
        &mut self,
        files: &FileService,
        id: DeviceId,
        le_address: Option<Address>,
    ) -> anyhow::Result<()> {
        let (ready, receiver) = mpsc::sync_channel(1);
        match self.target {
            Target::Usb => {
                self.permitted = Arc::new(AtomicBool::new(true));
                let permitted = Arc::clone(&self.permitted);
                thread::Builder::new()
                    .name("llts-usb".into())
                    .spawn(move || {
                        if let Err(error) = usb_bridge(&ready, &permitted) {
                            tracing::debug!(%error, "USB lane unavailable");
                        }
                    })?;
            }
            Target::Rfcomm(address) => self.dial(address, None, ready)?,
            Target::L2cap => {
                let (Some(address), Some(psm)) = (le_address, files.l2cap_psm(&id)) else {
                    return Ok(());
                };
                self.dial(address, Some(psm), ready)?;
            }
        }
        self.pending = Some((id, receiver));
        self.attached = false;
        self.next_attempt = Instant::now() + Duration::from_secs(10);
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct NativeLanes {
    adapters: Vec<Adapter>,
    sightings: BTreeMap<DeviceId, Address>,
}

impl NativeLanes {
    pub(super) fn observe_ble(&mut self, address: Address, peer: Option<DeviceId>) {
        // A late removal for the previous address must not erase the new one.
        self.sightings.retain(|_, current| *current != address);
        if let Some(id) = peer {
            self.sightings.insert(id, address);
        }
    }

    pub(super) fn next_poll(&self) -> Option<Duration> {
        self.adapters
            .iter()
            .any(|adapter| adapter.pending.is_some() && !adapter.attached)
            .then_some(Duration::from_millis(100))
    }

    pub(super) fn configured() -> Self {
        let mut targets = Vec::new();
        if std::env::var("CROWNLINK_USB").is_ok_and(|v| v == "1") {
            targets.push(Target::Usb);
        }
        if std::env::var("CROWNLINK_L2CAP").is_ok_and(|v| v == "1") {
            targets.push(Target::L2cap);
        } else if let Some(address) = std::env::var("CROWNLINK_BLUETOOTH")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            targets.push(Target::Rfcomm(address));
        }
        Self {
            sightings: BTreeMap::new(),
            adapters: targets
                .into_iter()
                .map(|target| Adapter {
                    target,
                    next_attempt: Instant::now(),
                    bluetooth: None,
                    attached: false,
                    permitted: Arc::default(),
                    pending: None,
                })
                .collect(),
        }
    }

    pub(super) fn update(&mut self, files: &FileService, node: &Node) {
        if self.adapters.is_empty() {
            return;
        }
        self.sightings.retain(|id, _| node.device(id).is_some());
        let mut phones = node.devices().filter(|device| {
            device.connected
                && device.available.contains(Feature::Files)
                && matches!(device.class, DeviceClass::Phone | DeviceClass::Tablet)
        });
        let peer = phones
            .next()
            .filter(|_| phones.next().is_none())
            .map(|p| p.id);
        for adapter in &mut self.adapters {
            if let Some((id, receiver)) = &adapter.pending {
                if Some(*id) != peer {
                    adapter.permitted.store(false, Ordering::Release);
                }
                match receiver.try_recv() {
                    Ok(socket) if Some(*id) == peer => {
                        if let Err(error) = files.attach(id, adapter.target.profile(), socket) {
                            tracing::debug!(%error, "could not attach device lane");
                        }
                        adapter.attached = true;
                    }
                    Ok(_) | Err(mpsc::TryRecvError::Disconnected) => adapter.pending = None,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            let Some(id) = peer else { continue };
            if adapter.pending.is_none()
                && Instant::now() >= adapter.next_attempt
                && let Err(error) = adapter.start(files, id, self.sightings.get(&id).copied())
            {
                adapter.next_attempt = Instant::now() + Duration::from_secs(10);
                tracing::debug!(%error, "could not start device lane");
            }
        }
    }
}

fn usb_bridge(ready: &SyncSender<UnixStream>, permitted: &AtomicBool) -> anyhow::Result<()> {
    let (reader, writer, shutdown) =
        usb_accessory::connect_while(&CROWNLINK_ACCESSORY, || permitted.load(Ordering::Acquire))?
            .split();
    let (stream, endpoint) = UnixStream::pair()?;
    if ready.send(stream).is_ok() {
        pump(
            endpoint,
            reader,
            writer,
            &shutdown,
            crate::peer::medium::UsbAccessoryWriter::finish,
        )?;
    }
    Ok(())
}

// Start the authentication deadline only after USB enumeration or Bluetooth setup.
fn bridge(ready: &SyncSender<UnixStream>, link: DuplexLink) -> anyhow::Result<()> {
    let (stream, endpoint) = UnixStream::pair()?;
    if ready.send(stream).is_ok() {
        pump(
            endpoint,
            link.reader,
            link.writer,
            &link.shutdown,
            Write::flush,
        )?;
    }
    Ok(())
}

fn pump<W: Write>(
    mut endpoint: UnixStream,
    mut reader: impl Read + Send + 'static,
    mut writer: W,
    shutdown: &crate::peer::medium::ShutdownHandle,
    finish: impl FnOnce(&mut W) -> io::Result<()>,
) -> io::Result<()> {
    let mut incoming = endpoint.try_clone()?;
    let stop = shutdown.clone();
    let read = thread::Builder::new()
        .name("llts-device-read".into())
        .spawn(move || {
            let _ = io::copy(&mut reader, &mut incoming);
            let _ = incoming.shutdown(Shutdown::Both);
            let _ = stop.shutdown();
        })?;
    let result = forward(&mut endpoint, &mut writer).and_then(|()| finish(&mut writer));
    let _ = endpoint.shutdown(Shutdown::Both);
    let _ = shutdown.shutdown();
    let _ = read.join();
    result
}

fn forward(source: &mut impl Read, destination: &mut impl Write) -> io::Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        destination.write_all(buffer.split_at(count).0)?;
        destination.flush()?;
    }
}

#[test]
fn address_rotation_preserves_the_latest_sighting_and_removes_reused_addresses() {
    let mut lanes = NativeLanes::default();
    let phone = DeviceId([1; 32]);
    let other = DeviceId([2; 32]);
    let first = Address([1; 6]);
    let next = Address([2; 6]);
    lanes.observe_ble(first, Some(phone));
    lanes.observe_ble(next, Some(phone));
    lanes.observe_ble(first, None);
    assert_eq!(lanes.sightings.get(&phone), Some(&next));
    lanes.observe_ble(next, Some(other));
    assert!(!lanes.sightings.contains_key(&phone));
    lanes.observe_ble(next, None);
    assert!(lanes.sightings.is_empty());
}
