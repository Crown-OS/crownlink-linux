use crownos_ipc::{postcard, EventMsg, Message};

use crate::ipc::proto::{self, Event};

/// The event in `message`, or `None` if this build does not know it.
///
/// Take messages from one queue (`Client::next_event_raw`). To take one type of event at a time
/// changes their order, and an old connection event can then replace a newer device list.
#[must_use]
pub fn decode_event(message: &Message) -> Option<Event> {
    macro_rules! decode {
        ($($event:ident),+ $(,)?) => {
            match message.selector {
                $(<proto::$event as EventMsg>::SELECTOR => {
                    postcard::from_bytes(&message.payload).ok().map(Event::$event)
                })+
                _ => None,
            }
        };
    }
    decode!(
        DeviceConnected,
        DevicesChanged,
        PairingRequest,
        PairingResult,
        CallStateChanged,
        MediaChanged,
        BatteryChanged,
        HotspotChanged,
        FeatureChanged,
        FeatureFailed,
        MessageChanged,
        CollectionsChanged,
        CaptureFinished,
        TransferChanged,
        AudioRoutesChanged,
        FocusChanged,
        LiveActivitiesChanged,
        WifiReceived,
        LocalRingChanged,
        ViewerResized,
        MonitorTitleChanged,
    )
}

#[cfg(test)]
mod tests {
    use crownos_ipc::Kind;

    use super::*;
    use crate::ipc::proto::{DeviceId, HotspotChanged};

    fn message(selector: u64, payload: Vec<u8>) -> Message {
        Message {
            kind: Kind::Event,
            selector,
            req_id: 0,
            payload,
            fds: Vec::new(),
        }
    }

    #[test]
    fn known_events_decode_and_others_do_not() -> Result<(), postcard::Error> {
        let event = HotspotChanged {
            id: DeviceId([1; 32]),
            enabled: true,
        };
        let payload = postcard::to_stdvec(&event)?;
        let known = message(HotspotChanged::SELECTOR, payload.clone());
        assert!(matches!(
            decode_event(&known),
            Some(Event::HotspotChanged(decoded)) if decoded == event
        ));
        assert!(decode_event(&message(0, payload)).is_none());
        let garbled = message(HotspotChanged::SELECTOR, vec![1]);
        assert!(decode_event(&garbled).is_none());
        Ok(())
    }
}
