use super::{bridge, TIMEOUT};
use crate::peer::medium::{l2cap, rfcomm, LinkSecurity};
use bluer::{Address, AddressType, Session};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::SyncSender;
use tokio::sync::mpsc;

pub(super) struct Attempt {
    pub address: Address,
    pub ready: SyncSender<UnixStream>,
    pub psm: Option<u16>,
}

/// Keep the BlueZ profile registered across reconnects. Blocking stream I/O
/// runs separately so the D-Bus connection can still process callbacks.
pub(super) fn start() -> std::io::Result<mpsc::Sender<Attempt>> {
    let (sender, mut attempts) = mpsc::channel::<Attempt>(1);
    std::thread::Builder::new()
        .name("llts-bluez".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::warn!(%error, "Bluetooth runtime unavailable");
                    return;
                }
            };
            runtime.block_on(async {
                let mut client = None;
                while let Some(attempt) = attempts.recv().await {
                    if let Err(error) = connect(&mut client, attempt).await {
                        tracing::debug!(%error, "Bluetooth lane unavailable");
                    }
                }
            });
        })?;
    Ok(sender)
}

async fn connect(
    client: &mut Option<rfcomm::RfcommClient>,
    attempt: Attempt,
) -> anyhow::Result<()> {
    let Attempt {
        address,
        ready,
        psm,
    } = attempt;
    let link = if let Some(psm) = psm {
        let session = Session::new().await?;
        let device = session.default_adapter().await?.device(address)?;
        let address_type = device.address_type().await?;
        anyhow::ensure!(
            address_type != AddressType::BrEdr,
            "no LE identity for device"
        );
        tokio::task::spawn_blocking(move || {
            l2cap::connect(address, address_type, psm, LinkSecurity::Low, TIMEOUT)
        })
        .await??
    } else {
        if client.is_none() {
            *client = Some(rfcomm::RfcommClient::register(Session::new().await?).await?);
        }
        let Some(profile) = client.as_mut() else {
            return Ok(());
        };
        match profile.connect(address, TIMEOUT).await {
            Ok(socket) => socket,
            Err(error) => {
                if matches!(error, crate::peer::medium::MediumError::ProfileClosed) {
                    *client = None;
                }
                return Err(error.into());
            }
        }
    };
    tokio::task::spawn_blocking(move || bridge(&ready, link.into_duplex())).await?
}
