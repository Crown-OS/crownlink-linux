//! What every client of the `crownlink` service needs to show devices truthfully: the state of
//! each device, and how to get back to the truth after lost events or a lost connection.
//!
//! The service does not replay its events and drops them for a slow client. A client thus:
//!
//! 1. subscribes, reads `devices`, and gives the answer to [`Roster::adopt`],
//! 2. gives each event to [`Roster::apply`], in the order [`decode_event`] reads them,
//! 3. reads the topics of each [`Gained`] feature, drops an answer that is not
//!    [current](Roster::is_current) when it comes, and forgets the topics of each [`Lost`] one,
//! 4. reads everything again when [`Resync`] says so,
//! 5. on a lost connection drops its requests, gives the roster an empty list, waits for
//!    [`Backoff`], and starts from step 1. It does not send a request again: the first one may
//!    have worked.
//!
//! This module does no input or output, and it is available without the `daemon` feature.

mod backoff;
mod event;
mod resync;
mod roster;
mod status;
mod topic;

pub use backoff::Backoff;
pub use event::decode_event;
pub use resync::Resync;
pub use roster::{Changes, Gained, Lost, Roster, Update};
pub use status::{DeviceStatus, LinkId};
pub use topic::{calls_topic, hotspot_topic};
