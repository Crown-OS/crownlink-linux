use super::*;
use crate::ipc::proto::{
    BatteryChanged, DeviceClass, DeviceConnected, DevicesChanged, Feature, FeatureChanged,
    FeatureFailed, FeatureState, HotspotChanged, LinkKind, LocalRingChanged,
};

const PIXEL: DeviceId = DeviceId([1; 32]);
const TABLET: DeviceId = DeviceId([2; 32]);
const FULL: Battery = Battery {
    percent: 100,
    charging: true,
};

fn allowed() -> FeatureSet {
    [Feature::Battery, Feature::Hotspot, Feature::Camera]
        .into_iter()
        .collect()
}

fn info(id: DeviceId) -> DeviceInfo {
    DeviceInfo {
        id,
        name: "Pixel".to_owned(),
        class: DeviceClass::Phone,
        trusted: true,
        connected: true,
        link: LinkKind::Lan,
        battery: Some(FULL),
        features: allowed(),
        active: FeatureSet::EMPTY.with(Feature::Camera),
    }
}

fn away(id: DeviceId) -> DeviceInfo {
    DeviceInfo {
        connected: false,
        ..info(id)
    }
}

fn roster_of(devices: Vec<DeviceInfo>) -> Roster {
    let mut roster = Roster::default();
    roster.adopt(devices);
    roster
}

fn connection(id: DeviceId, connected: bool) -> Event {
    Event::DeviceConnected(DeviceConnected {
        id,
        name: "Pixel".to_owned(),
        connected,
    })
}

fn hotspot(id: DeviceId, enabled: bool) -> Event {
    Event::HotspotChanged(HotspotChanged { id, enabled })
}

fn feature(id: DeviceId, feature: Feature, state: FeatureState) -> Event {
    Event::FeatureChanged(FeatureChanged { id, feature, state })
}

fn status(roster: &Roster, id: DeviceId) -> DeviceStatus {
    roster
        .device(id)
        .cloned()
        .unwrap_or_else(|| DeviceStatus::new(away(id)))
}

fn lost(device: DeviceId, features: FeatureSet) -> Update {
    Update::Changed(Changes {
        gained: Vec::new(),
        lost: vec![Lost { device, features }],
    })
}

#[test]
fn trust_connection_permission_and_activity_are_separate() {
    let nearby = DeviceInfo {
        trusted: false,
        ..info(TABLET)
    };
    let roster = roster_of(vec![away(PIXEL), nearby]);

    let away = status(&roster, PIXEL);
    assert!(away.info().trusted && !away.info().connected);
    assert_eq!(away.info().features, allowed(), "the user's choice stays");
    assert!(away.shared().is_empty() && away.info().active.is_empty());
    assert_eq!((away.link(), away.info().battery), (None, None));

    let nearby = status(&roster, TABLET);
    assert!(nearby.info().connected && nearby.link().is_none());
    assert!(nearby.info().features.is_empty() && nearby.info().active.is_empty());
}

#[test]
fn an_active_feature_the_user_forbids_is_not_shown_as_active() {
    let mut listed = info(PIXEL);
    listed.active = listed.active.with(Feature::Mic);
    let roster = roster_of(vec![listed]);
    let active: Vec<_> = status(&roster, PIXEL).info().active.iter().collect();
    assert_eq!(active, [Feature::Camera]);
}

#[test]
fn a_new_connection_starts_with_nothing_from_the_last_one() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    roster.apply(&hotspot(PIXEL, true));
    let first = status(&roster, PIXEL).link();

    assert_eq!(
        roster.apply(&connection(PIXEL, false)),
        lost(PIXEL, allowed())
    );
    assert_eq!(status(&roster, PIXEL).hotspot(), None);
    assert!(first.is_some_and(|link| !roster.is_current(link, Feature::Hotspot)));

    let update = roster.apply(&connection(PIXEL, true));
    let device = status(&roster, PIXEL);
    let second = device.link();
    assert!(second.is_some() && second != first);
    assert_eq!((device.hotspot(), device.info().battery), (None, None));
    assert!(device.info().active.is_empty());
    let gained = second.map(|link| Gained {
        link,
        features: allowed(),
    });
    assert_eq!(
        update,
        Update::Changed(Changes {
            gained: gained.into_iter().collect(),
            lost: Vec::new(),
        })
    );
}

#[test]
fn an_answer_from_an_old_connection_changes_nothing() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    let old = status(&roster, PIXEL).link();
    roster.apply(&connection(PIXEL, false));
    roster.apply(&connection(PIXEL, true));
    let answer = |roster: &mut Roster, link: Option<LinkId>| {
        link.map(|link| roster.set_hotspot(link, Some(true)))
    };
    assert_eq!(answer(&mut roster, old), Some(Update::Unchanged));
    assert_eq!(status(&roster, PIXEL).hotspot(), None);
    let current = status(&roster, PIXEL).link();
    assert_eq!(
        answer(&mut roster, current),
        Some(Update::Changed(Changes::default()))
    );
    assert_eq!(status(&roster, PIXEL).hotspot(), Some(true));
}

#[test]
fn a_revoked_feature_takes_its_status_and_late_events_do_not_restore_it() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    roster.apply(&hotspot(PIXEL, true));
    for revoked in [Feature::Hotspot, Feature::Battery, Feature::Camera] {
        assert_eq!(
            roster.apply(&feature(PIXEL, revoked, FeatureState::Disabled)),
            lost(PIXEL, FeatureSet::EMPTY.with(revoked))
        );
    }
    let revoked = status(&roster, PIXEL);
    assert!(revoked.info().active.is_empty() && revoked.info().features.is_empty());

    let late = [
        hotspot(PIXEL, true),
        Event::BatteryChanged(BatteryChanged {
            id: PIXEL,
            percent: 5,
            charging: false,
        }),
    ];
    for event in &late {
        assert_eq!(roster.apply(event), Update::Unchanged);
    }
    assert_eq!(
        roster.apply(&feature(PIXEL, Feature::Camera, FeatureState::Active)),
        Update::Relist,
        "only the listing can allow a feature"
    );
    assert_eq!(status(&roster, PIXEL), revoked);
}

#[test]
fn a_granted_feature_is_gained_from_the_listing() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    assert_eq!(
        roster.apply(&feature(PIXEL, Feature::Focus, FeatureState::Enabled)),
        Update::Relist
    );
    let mut listed = info(PIXEL);
    listed.features = listed.features.with(Feature::Focus);
    let changes = roster.adopt(vec![listed]);
    let gained: Vec<_> = changes
        .gained
        .iter()
        .map(|gained| gained.features)
        .collect();
    assert_eq!(gained, [FeatureSet::EMPTY.with(Feature::Focus)]);
}

#[test]
fn an_unpaired_device_loses_everything_and_is_new_if_it_returns() {
    let mut roster = roster_of(vec![info(PIXEL), info(TABLET)]);
    roster.apply(&hotspot(PIXEL, true));
    let old = status(&roster, PIXEL).link();
    let unpaired = Event::DevicesChanged(DevicesChanged {
        devices: vec![info(TABLET)],
    });
    assert_eq!(roster.apply(&unpaired), lost(PIXEL, allowed()));
    assert!(roster.device(PIXEL).is_none() && roster.shared(PIXEL).is_empty());

    let changes = roster.adopt(vec![info(PIXEL), info(TABLET)]);
    assert_eq!(changes.gained.len(), 1);
    assert_eq!(status(&roster, PIXEL).hotspot(), None);
    assert_ne!(status(&roster, PIXEL).link(), old);
}

#[test]
fn an_answer_from_before_a_revocation_does_not_fill_a_new_grant() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    let before = status(&roster, PIXEL).link();
    roster.apply(&feature(PIXEL, Feature::Hotspot, FeatureState::Disabled));
    let revoked = status(&roster, PIXEL).link();
    roster.adopt(vec![info(PIXEL)]);
    let granted = status(&roster, PIXEL).link();
    let current =
        |link: Option<LinkId>, feature| link.is_some_and(|link| roster.is_current(link, feature));

    assert!(!current(before, Feature::Hotspot) && !current(revoked, Feature::Hotspot));
    assert!(current(granted, Feature::Hotspot));
    assert!(
        current(before, Feature::Camera),
        "what stayed shared keeps its answers"
    );
    let late = before.map(|link| roster.set_hotspot(link, Some(true)));
    assert_eq!(late, Some(Update::Unchanged));
    assert_eq!(status(&roster, PIXEL).hotspot(), None);
}

#[test]
fn a_repeated_listing_keeps_the_link_and_what_only_events_said() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    roster.apply(&hotspot(PIXEL, true));
    let link = status(&roster, PIXEL).link();
    let listing = vec![info(PIXEL), info(PIXEL)];
    assert_eq!(roster.adopt(listing), Changes::default());
    assert_eq!(roster.devices().len(), 1, "one device listed twice is one");
    let device = status(&roster, PIXEL);
    assert_eq!((device.link(), device.hotspot()), (link, Some(true)));
}

#[test]
fn a_listing_without_a_battery_removes_one_from_a_lost_connection() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    let reconnected_unseen = DeviceInfo {
        battery: None,
        ..info(PIXEL)
    };
    roster.adopt(vec![reconnected_unseen]);
    assert_eq!(status(&roster, PIXEL).info().battery, None);
}

#[test]
fn a_listing_repairs_lost_events() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    let changes = roster.adopt(vec![away(PIXEL), info(TABLET)]);
    assert_eq!(
        changes.lost,
        [Lost {
            device: PIXEL,
            features: allowed()
        }]
    );
    let gained: Vec<_> = changes.gained.iter().map(|g| g.link.device()).collect();
    assert_eq!(gained, [TABLET]);
    let shared: Vec<_> = roster.everything_shared().collect();
    assert_eq!(shared, changes.gained);
}

#[test]
fn only_an_unknown_device_that_connects_asks_for_the_listing() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    assert_eq!(roster.apply(&connection(TABLET, true)), Update::Relist);
    let unchanged = [
        connection(TABLET, false),
        connection(PIXEL, true),
        hotspot(TABLET, true),
        feature(TABLET, Feature::Mic, FeatureState::Enabled),
        Event::LocalRingChanged(LocalRingChanged { by: None }),
    ];
    for event in &unchanged {
        assert_eq!(roster.apply(event), Update::Unchanged, "{event:?}");
    }
}

#[test]
fn a_failed_feature_stops_even_if_its_state_change_is_lost() {
    let mut roster = roster_of(vec![info(PIXEL)]);
    let failed = Event::FeatureFailed(FeatureFailed {
        id: PIXEL,
        feature: Feature::Camera,
        reason: "the phone went to sleep".to_owned(),
    });
    assert_eq!(
        roster.apply(&failed),
        Update::Changed(Changes::default()),
        "it stopped, and is still allowed"
    );
    assert!(status(&roster, PIXEL).info().active.is_empty());
    assert!(roster.shared(PIXEL).contains(Feature::Camera));
}
