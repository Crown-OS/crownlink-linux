use std::time::Duration;

/// The pauses between attempts to reach the service. Each failure doubles the pause.
#[derive(Debug, Clone)]
pub struct Backoff {
    first: Duration,
    longest: Duration,
    next: Duration,
}

impl Backoff {
    #[must_use]
    pub const fn new(first: Duration, longest: Duration) -> Self {
        let first = if first.as_nanos() > longest.as_nanos() {
            longest
        } else {
            first
        };
        Self {
            first,
            longest,
            next: first,
        }
    }

    /// How long to wait after a connection that held for `held`, zero if there was none.
    ///
    /// Only a connection that outlived the longest pause starts the pauses again, so a service
    /// that accepts and then fails at once is not retried at full speed.
    pub fn pause_after(&mut self, held: Duration) -> Duration {
        if held >= self.longest {
            self.next = self.first;
        }
        let pause = self.next;
        self.next = pause.saturating_mul(2).min(self.longest);
        pause
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: Duration = Duration::from_secs(1);
    const LONGEST: Duration = Duration::from_secs(5);

    #[test]
    fn initial_and_reset_pauses_respect_the_maximum() {
        let mut backoff = Backoff::new(LONGEST, FIRST);
        assert_eq!(backoff.pause_after(Duration::ZERO), FIRST);
        assert_eq!(backoff.pause_after(LONGEST), FIRST);
    }

    #[test]
    fn pauses_double_until_a_connection_holds() {
        let mut backoff = Backoff::new(FIRST, LONGEST);
        let pauses: Vec<_> = [0, 0, 1, 4, 0, 5, 0]
            .into_iter()
            .map(|held| backoff.pause_after(Duration::from_secs(held)).as_secs())
            .collect();
        assert_eq!(pauses, [1, 2, 4, 5, 5, 1, 2]);
    }
}
