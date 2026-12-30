use crate::ipc::proto::{Battery, DeviceId, DeviceInfo, Feature, FeatureSet, FeatureState};

/// One state of the link to a device. The link gets a new id when the device connects and when
/// it begins to share a feature, so an answer to a request made under an old id is known to be
/// stale: see [`Roster::is_current`](super::Roster::is_current).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LinkId {
    device: DeviceId,
    generation: u64,
}

impl LinkId {
    pub(super) const fn new(device: DeviceId, generation: u64) -> Self {
        Self { device, generation }
    }

    #[must_use]
    pub const fn device(self) -> DeviceId {
        self.device
    }
}

/// What is known about one device, with nothing in it that is no longer true.
///
/// Four facts stay separate: the device is *trusted* (paired), it is *connected*, the user
/// *allows* a feature, and the feature is *active*. An untrusted device is allowed nothing. A
/// device that is not linked has no active features, battery or hotspot, and those of a
/// feature go when the user stops allowing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceStatus {
    info: DeviceInfo,
    hotspot: Option<bool>,
    link: Option<LinkId>,
    shared: FeatureSet,
    /// The generation of the link that began to share each feature, in the order of
    /// [`Feature::ALL`].
    shared_since: [u64; Feature::ALL.len()],
}

impl DeviceStatus {
    pub(super) const fn new(info: DeviceInfo) -> Self {
        Self {
            info,
            hotspot: None,
            link: None,
            shared: FeatureSet::EMPTY,
            shared_since: [0; Feature::ALL.len()],
        }
    }

    /// The device as the service lists it, less what is stale.
    #[must_use]
    pub const fn info(&self) -> &DeviceInfo {
        &self.info
    }

    #[must_use]
    pub const fn id(&self) -> DeviceId {
        self.info.id
    }

    /// The link as it is now, to tie a request to. `None` unless the device is trusted and connected.
    #[must_use]
    pub const fn link(&self) -> Option<LinkId> {
        self.link
    }

    /// Whether the device's own hotspot is on. `None` until the device said.
    #[must_use]
    pub const fn hotspot(&self) -> Option<bool> {
        self.hotspot
    }

    /// The allowed features of a linked device: what it can publish and be asked for now.
    #[must_use]
    pub const fn shared(&self) -> FeatureSet {
        self.shared
    }

    /// Whether the device has shared `feature` without a break since `link`.
    pub(super) fn shares_since(&self, link: LinkId, feature: Feature) -> bool {
        self.shared.contains(feature)
            && Feature::ALL
                .iter()
                .zip(&self.shared_since)
                .any(|(shared, since)| *shared == feature && *since <= link.generation)
    }

    /// Takes `info` as the truth. The service lists each battery that it knows, so a listing
    /// without one means that the last one is out of date.
    pub(super) fn refresh(&mut self, info: DeviceInfo) {
        self.info = info;
    }

    pub(super) fn set_connected(&mut self, name: &str, connected: bool) {
        if self.info.name != name {
            name.clone_into(&mut self.info.name);
        }
        self.info.connected = connected;
    }

    pub(super) const fn set_battery(&mut self, battery: Battery) {
        self.info.battery = Some(battery);
    }

    pub(super) const fn set_hotspot(&mut self, enabled: Option<bool>) {
        self.hotspot = enabled;
    }

    pub(super) const fn set_allowed(&mut self, features: FeatureSet) {
        self.info.features = features;
    }

    pub(super) const fn set_active(&mut self, feature: Feature, active: bool) {
        self.info.active = if active {
            self.info.active.with(feature)
        } else {
            self.info.active.without(feature)
        };
    }

    /// Applies a feature's new state. Returns false when the event says more is shared than is
    /// known here: only the listing can add to what the user allows, because an event from
    /// before a revocation can arrive after it.
    pub(super) const fn set_feature(&mut self, feature: Feature, state: FeatureState) -> bool {
        match state {
            FeatureState::Disabled => {
                self.info.features = self.info.features.without(feature);
                true
            }
            FeatureState::Enabled => {
                self.set_active(feature, false);
                self.info.features.contains(feature)
            }
            FeatureState::Active if self.shared().contains(feature) => {
                self.set_active(feature, true);
                true
            }
            FeatureState::Active => false,
        }
    }

    /// Gives the device a new link, made from `next_generation`, if it connected or began to
    /// share a feature, then removes all that is stale. Every change to a status ends with this.
    pub(super) fn settle(&mut self, next_generation: &mut u64) {
        if !self.info.trusted {
            self.info.features = FeatureSet::EMPTY;
        }
        let linked = self.info.trusted && self.info.connected;
        let shared = if linked {
            self.info.features
        } else {
            FeatureSet::EMPTY
        };
        let gained = shared.difference(self.shared);
        if !linked {
            self.link = None;
        } else if self.link.is_none() || !gained.is_empty() {
            self.link = Some(LinkId::new(self.info.id, *next_generation));
            for (feature, since) in Feature::ALL.iter().zip(&mut self.shared_since) {
                if gained.contains(*feature) {
                    *since = *next_generation;
                }
            }
            *next_generation += 1;
        }
        self.shared = shared;
        self.info.active = self.info.active.intersection(shared);
        if !shared.contains(Feature::Battery) {
            self.info.battery = None;
        }
        if !shared.contains(Feature::Hotspot) {
            self.hotspot = None;
        }
    }
}
