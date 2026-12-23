use crate::ipc::proto::{Direction, Transfer, TransferState};
use crate::ipc::server::DaemonEvent;
use crate::peer::convert::ipc_id;
use llts_node::multipath::FileEvent;
use llts_signaling::device::DeviceId;
use std::path::Path;

use tokio::sync::mpsc;

pub(super) fn report(events: &mpsc::Sender<DaemonEvent>, peer: DeviceId, event: FileEvent) {
    let (id, path, direction, state, done, total) = match event {
        FileEvent::Progress {
            id,
            source,
            delivered,
            total,
        } => (
            id,
            source,
            Direction::ToPeer,
            TransferState::Running,
            delivered,
            total,
        ),
        FileEvent::Sent { id, source } => completed(id, source, Direction::ToPeer),
        FileEvent::Receiving {
            id,
            name,
            delivered,
            total,
        } => (
            id,
            name.into(),
            Direction::FromPeer,
            TransferState::Running,
            delivered,
            total,
        ),
        FileEvent::ReceiveFailed { id, name, reason } => (
            id,
            name.into(),
            Direction::FromPeer,
            TransferState::Failed(reason),
            0,
            0,
        ),
        FileEvent::Received { id, path } => completed(id, path, Direction::FromPeer),
        FileEvent::SendFailed { id, source, reason } => (
            id,
            source,
            Direction::ToPeer,
            TransferState::Failed(reason),
            0,
            0,
        ),
        FileEvent::Failed(reason) => {
            tracing::warn!(%peer, reason, "file transfer failed");
            return;
        }
    };
    let name = Path::new(&path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let transfer = Transfer {
        id,
        device: ipc_id(peer),
        name,
        direction,
        state,
        done,
        total,
    };
    if let Err(error) = events.try_send(DaemonEvent::Transfer(transfer)) {
        tracing::warn!(%peer, %error, "file notification unavailable");
    }
}

fn completed(
    id: u32,
    path: std::path::PathBuf,
    direction: Direction,
) -> (u32, std::path::PathBuf, Direction, TransferState, u64, u64) {
    let size = path.metadata().map_or(0, |info| info.len());
    let state = TransferState::Finished {
        path: path.display().to_string(),
    };
    (id, path, direction, state, size, size)
}
