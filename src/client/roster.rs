use super::status::{DeviceStatus, LinkId};
use crate::ipc::proto::{Battery, DeviceId, DeviceInfo, Event, Feature, FeatureSet};

/// Features a linked device now shares and did not before. Read what it publishes for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gained {
    pub link: LinkId,
    pub features: FeatureSet,
}

/// Features a device no longer shares. Forget what it published for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lost {
    pub device: DeviceId,
    pub features: FeatureSet,
}

/// How the shared features moved. A connection gains all that the user allows, and a
/// disconnection, a revocation and an unpaired device lose what they had.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub gained: Vec<Gained>,
    pub lost: Vec<Lost>,
}

/// What an event did to a [`Roster`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// The event is not about the devices, or it said nothing new or nothing credible.
    Unchanged,
    Changed(Changes),
    /// The event shows that an earlier one was lost. Read `devices` again and
    /// [`adopt`](Roster::adopt) the answer before the next event.
    Relist,
}

/// Every device the service listed, kept current from its events.
#[derive(Debug, Default)]
pub struct Roster {
    devices: Vec<DeviceStatus>,
    next_generation: u64,
}

impl Roster {
    /// The devices, in the order the service listed them.
    #[must_use]
    pub fn devices(&self) -> &[DeviceStatus] {
        &self.devices
    }

    #[must_use]
    pub fn device(&self, id: DeviceId) -> Option<&DeviceStatus> {
        self.devices.iter().find(|status| status.id() == id)
    }

    /// The features `id` shares now: empty unless it is trusted and connected.
    #[must_use]
    pub fn shared(&self, id: DeviceId) -> FeatureSet {
        self.device(id)
            .map_or(FeatureSet::EMPTY, DeviceStatus::shared)
    }

    /// Whether an answer about `feature` to a request made under `link` is still true. It is
    /// not if the device disconnected or stopped sharing the feature since, even if it now
    /// shares it again.
    #[must_use]
    pub fn is_current(&self, link: LinkId, feature: Feature) -> bool {
        self.device(link.device())
            .is_some_and(|status| status.shares_since(link, feature))
    }

    /// All that is shared, as if it was just gained: what to read when events may be lost.
    pub fn everything_shared(&self) -> impl Iterator<Item = Gained> + '_ {
        self.devices.iter().filter_map(|status| {
            Some(Gained {
                link: status.link()?,
                features: status.shared(),
            })
        })
    }

    /// Takes `listing` as the whole truth about which devices exist and what they may do.
    pub fn adopt(&mut self, listing: Vec<DeviceInfo>) -> Changes {
        let before = self.sharing();
        let mut previous = std::mem::take(&mut self.devices);
        for info in listing {
            if self.device(info.id).is_some() {
                continue;
            }
            let held = previous.iter().position(|status| status.id() == info.id);
            let mut status = match held {
                Some(index) => {
                    let mut status = previous.swap_remove(index);
                    status.refresh(info);
                    status
                }
                None => DeviceStatus::new(info),
            };
            status.settle(&mut self.next_generation);
            self.devices.push(status);
        }
        self.changes_since(&before)
    }

    pub fn apply(&mut self, event: &Event) -> Update {
        match event {
            Event::DevicesChanged(changed) => Update::Changed(self.adopt(changed.devices.clone())),
            Event::DeviceConnected(changed) => {
                if changed.connected && self.device(changed.id).is_none() {
                    return Update::Relist;
                }
                self.edit(changed.id, |status| {
                    status.set_connected(&changed.name, changed.connected);
                })
            }
            Event::BatteryChanged(changed) => self.edit(changed.id, |status| {
                status.set_battery(Battery {
                    percent: changed.percent,
                    charging: changed.charging,
                });
            }),
            Event::HotspotChanged(changed) => self.edit(changed.id, |status| {
                status.set_hotspot(Some(changed.enabled));
            }),
            Event::FeatureChanged(changed) => {
                let mut credible = true;
                let update = self.edit(changed.id, |status| {
                    credible = status.set_feature(changed.feature, changed.state);
                });
                if credible {
                    update
                } else {
                    Update::Relist
                }
            }
            Event::FeatureFailed(failed) => self.edit(failed.id, |status| {
                status.set_active(failed.feature, false);
            }),
            _ => Update::Unchanged,
        }
    }

    /// Records what the user allows `id`: the answer of `features`, or a choice just made in
    /// this client, which that answer then confirms or corrects.
    pub fn set_allowed(&mut self, id: DeviceId, features: FeatureSet) -> Update {
        self.edit(id, |status| status.set_allowed(features))
    }

    /// Records the hotspot as an answer to a request made under `link` gave it, or as this
    /// client just asked it to be. A stale answer changes nothing.
    pub fn set_hotspot(&mut self, link: LinkId, enabled: Option<bool>) -> Update {
        if !self.is_current(link, Feature::Hotspot) {
            return Update::Unchanged;
        }
        self.edit(link.device(), |status| status.set_hotspot(enabled))
    }

    fn edit(&mut self, id: DeviceId, change: impl FnOnce(&mut DeviceStatus)) -> Update {
        let Some(status) = self.devices.iter_mut().find(|status| status.id() == id) else {
            return Update::Unchanged;
        };
        let before = status.clone();
        change(status);
        status.settle(&mut self.next_generation);
        if *status == before {
            return Update::Unchanged;
        }
        let mut changes = Changes::default();
        changes.compare(id, before.shared(), Some(&*status));
        Update::Changed(changes)
    }

    fn sharing(&self) -> Vec<(DeviceId, FeatureSet)> {
        self.devices
            .iter()
            .map(|status| (status.id(), status.shared()))
            .collect()
    }

    fn changes_since(&self, before: &[(DeviceId, FeatureSet)]) -> Changes {
        let mut changes = Changes::default();
        for &(id, shared) in before {
            changes.compare(id, shared, self.device(id));
        }
        for status in &self.devices {
            if !before.iter().any(|(id, _)| *id == status.id()) {
                changes.compare(status.id(), FeatureSet::EMPTY, Some(status));
            }
        }
        changes
    }
}

impl Changes {
    fn compare(&mut self, device: DeviceId, before: FeatureSet, now: Option<&DeviceStatus>) {
        let shared = now.map_or(FeatureSet::EMPTY, DeviceStatus::shared);
        let gained = shared.difference(before);
        let lost = before.difference(shared);
        if let Some(link) = now.and_then(DeviceStatus::link)
            && !gained.is_empty()
        {
            self.gained.push(Gained {
                link,
                features: gained,
            });
        }
        if !lost.is_empty() {
            self.lost.push(Lost {
                device,
                features: lost,
            });
        }
    }
}

#[cfg(test)]
mod tests;
