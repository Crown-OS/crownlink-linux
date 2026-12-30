//! The two `state` topics that no other method reports.
//!
//! The service returns a topic as the device published it: the llts-signaling document,
//! postcard-encoded. Only the leading fields are read here, and postcard ignores the rest.

use crownos_ipc::postcard;
use serde::Deserialize;

use crate::ipc::proto::CallInfo;

/// llts-signaling's `Hotspot { enabled, ssid }`.
#[derive(Deserialize)]
struct Hotspot {
    enabled: bool,
}

/// llts-signaling's `CallState { calls }`. Its calls have the fields of [`CallInfo`].
#[derive(Deserialize)]
struct Calls {
    calls: Vec<CallInfo>,
}

/// Whether the hotspot is on, from `Topic::Hotspot`. `None` when the device did not say.
#[must_use]
pub fn hotspot_topic(document: Option<&[u8]>) -> Option<bool> {
    let hotspot: Hotspot = postcard::from_bytes(document?).ok()?;
    Some(hotspot.enabled)
}

/// The calls the device itself reports, from `Topic::Calls`. Calls of this computer's own
/// hands-free link are not in it.
#[must_use]
pub fn calls_topic(document: Option<&[u8]>) -> Vec<CallInfo> {
    document
        .and_then(|bytes| postcard::from_bytes::<Calls>(bytes).ok())
        .map(|state| state.calls)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::proto::CallStatus;

    #[test]
    fn documents_decode_as_the_device_publishes_them() -> Result<(), postcard::Error> {
        let published = postcard::to_stdvec(&(true, Some("Pixel hotspot")))?;
        assert_eq!(hotspot_topic(Some(&published)), Some(true));

        let call = CallInfo {
            call_id: "7".to_owned(),
            number: "123".to_owned(),
            contact_name: Some("Mum".to_owned()),
            status: CallStatus::Active,
            answered_unix_ms: Some(1),
        };
        let published = postcard::to_stdvec(&(vec![call.clone()],))?;
        assert_eq!(calls_topic(Some(&published)), [call]);
        Ok(())
    }

    #[test]
    fn a_missing_or_garbled_document_says_nothing() {
        assert_eq!(hotspot_topic(None), None);
        assert_eq!(hotspot_topic(Some(&[])), None);
        assert!(calls_topic(None).is_empty());
        assert!(calls_topic(Some(&[0xff, 0xff])).is_empty());
    }
}
