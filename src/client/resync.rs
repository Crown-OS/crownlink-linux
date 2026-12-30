use std::time::{Duration, Instant};

/// When a client must read the service's state again, because events may have been lost.
///
/// The service drops an event only when older messages already fill the client's queue. The
/// client reads those messages after the loss, so a read that follows them finds the truth. A
/// client that hears nothing has lost nothing, and never wakes up for this.
#[derive(Debug, Clone, Default)]
pub struct Resync {
    due: Option<Instant>,
}

impl Resync {
    /// How long events may continue before the state is read again.
    pub const DELAY: Duration = Duration::from_secs(30);

    /// An event arrived at `now`. Later events do not move the read.
    pub fn heard_event(&mut self, now: Instant) {
        self.due.get_or_insert(now + Self::DELAY);
    }

    /// The state is about to be read.
    pub const fn start(&mut self) {
        self.due = None;
    }

    #[must_use]
    pub const fn due(&self) -> Option<Instant> {
        self.due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_of_events_is_one_read_and_silence_is_none() {
        let start = Instant::now();
        let mut resync = Resync::default();
        assert_eq!(resync.due(), None);
        resync.heard_event(start);
        resync.heard_event(start + Duration::from_secs(20));
        assert_eq!(resync.due(), Some(start + Resync::DELAY));
        resync.start();
        assert_eq!(resync.due(), None);
    }
}
