//! When to try a federated server again.
//!
//! A peer goes away for two very different reasons, and one schedule has to
//! suit both. A restart — `herdr server live-handoff`, a deploy, a crash and
//! respawn — is back within seconds, so the first retry should be quick enough
//! that the outage is barely visible. A machine that is off, or an ssh route
//! that is down, may be gone for hours, and hammering it costs a connection
//! attempt every time.
//!
//! So: retry almost immediately, then back off, then settle into a slow poll.
//! Nothing here opens a socket; it only decides when something else should.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How soon after losing a server to try the first time.
const FIRST_RETRY: Duration = Duration::from_millis(500);

/// The slowest we ever poll a server that stays away.
const MAX_RETRY: Duration = Duration::from_secs(30);

/// The wait before attempt number `attempts` (0 being the first).
///
/// Doubles from [`FIRST_RETRY`] and stops at [`MAX_RETRY`]: 0.5s, 1s, 2s, 4s,
/// 8s, 16s, then every 30s for as long as it takes.
fn backoff(attempts: u32) -> Duration {
    FIRST_RETRY
        .saturating_mul(1u32.checked_shl(attempts.min(16)).unwrap_or(u32::MAX))
        .min(MAX_RETRY)
}

#[derive(Debug)]
struct Entry {
    attempts: u32,
    next_attempt: Instant,
}

/// Which servers are waiting to be retried, and when.
#[derive(Debug, Default)]
pub(crate) struct ReconnectSchedule {
    entries: HashMap<String, Entry>,
}

impl ReconnectSchedule {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Starts retrying a server that has just gone away.
    ///
    /// Called again for a server already waiting, this leaves the existing
    /// schedule alone: repeated loss reports must not keep resetting the
    /// backoff to its shortest wait.
    pub(crate) fn lost(&mut self, handle: &str, now: Instant) {
        self.entries.entry(handle.to_owned()).or_insert(Entry {
            attempts: 0,
            next_attempt: now + backoff(0),
        });
    }

    /// The servers whose next attempt is due, in a stable order.
    pub(crate) fn due(&self, now: Instant) -> Vec<String> {
        let mut due: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.next_attempt <= now)
            .map(|(handle, _)| handle.clone())
            .collect();
        due.sort();
        due
    }

    /// Records that an attempt failed, and pushes the next one further out.
    pub(crate) fn failed(&mut self, handle: &str, now: Instant) {
        if let Some(entry) = self.entries.get_mut(handle) {
            entry.attempts = entry.attempts.saturating_add(1);
            entry.next_attempt = now + backoff(entry.attempts);
        }
    }

    /// Stops retrying a server that is back.
    pub(crate) fn succeeded(&mut self, handle: &str) {
        self.entries.remove(handle);
    }

    /// Stops retrying a server the user has let go of.
    ///
    /// Distinct from [`Self::succeeded`] only in why: a detached server must
    /// not keep being dialled, or it would reappear in a sidebar that was
    /// deliberately tidied.
    pub(crate) fn forget(&mut self, handle: &str) {
        self.entries.remove(handle);
    }

    #[cfg(test)]
    pub(crate) fn is_waiting(&self, handle: &str) -> bool {
        self.entries.contains_key(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A restart is back in seconds, so the first retry has to be quick enough
    /// that a deploy is barely visible.
    #[test]
    fn the_first_retry_comes_quickly() {
        let now = Instant::now();
        let mut schedule = ReconnectSchedule::new();
        schedule.lost("box", now);

        assert!(schedule.due(now).is_empty(), "not immediately");
        assert!(
            schedule.due(now + Duration::from_millis(499)).is_empty(),
            "not before the first wait is up"
        );
        assert_eq!(schedule.due(now + FIRST_RETRY), vec!["box".to_owned()]);
    }

    /// A machine that is off should not be dialled every half second forever.
    #[test]
    fn repeated_failures_back_off_and_then_settle() {
        let now = Instant::now();
        let mut schedule = ReconnectSchedule::new();
        schedule.lost("box", now);

        let mut waits = Vec::new();
        let mut at = now;
        for _ in 0..8 {
            at += Duration::from_secs(60); // well past due
            let before = at;
            schedule.failed("box", before);
            // Find the wait by bisecting on `due`.
            let mut wait = Duration::from_millis(0);
            while schedule.due(before + wait).is_empty() {
                wait += Duration::from_millis(100);
            }
            waits.push(wait);
        }

        assert!(
            waits[0] < waits[1] && waits[1] < waits[2],
            "the wait grows: {waits:?}"
        );
        assert!(
            waits.iter().all(|wait| *wait <= MAX_RETRY),
            "and never exceeds the cap: {waits:?}"
        );
        assert_eq!(
            *waits.last().expect("waits recorded"),
            MAX_RETRY,
            "settling at the cap rather than growing without bound"
        );
    }

    /// Losing a server reports itself more than once — the wire drops and the
    /// API socket drops. That must not keep restarting the backoff, or a dead
    /// host would be dialled at the shortest interval forever.
    #[test]
    fn a_repeated_loss_does_not_reset_the_backoff() {
        let now = Instant::now();
        let mut schedule = ReconnectSchedule::new();
        schedule.lost("box", now);
        schedule.failed("box", now);
        schedule.failed("box", now);

        let after_backoff = schedule.due(now + FIRST_RETRY);
        assert!(
            after_backoff.is_empty(),
            "two failures have pushed the next attempt out"
        );

        schedule.lost("box", now);
        assert!(
            schedule.due(now + FIRST_RETRY).is_empty(),
            "a fresh loss report must not pull it back in"
        );
    }

    /// A server that came back stops costing anything.
    #[test]
    fn success_stops_the_retries() {
        let now = Instant::now();
        let mut schedule = ReconnectSchedule::new();
        schedule.lost("box", now);
        schedule.succeeded("box");

        assert!(!schedule.is_waiting("box"));
        assert!(schedule.due(now + Duration::from_secs(3600)).is_empty());
    }

    /// Several servers can be away at once, and each keeps its own place.
    #[test]
    fn servers_are_retried_independently() {
        let now = Instant::now();
        let mut schedule = ReconnectSchedule::new();
        schedule.lost("alpha", now);
        schedule.lost("beta", now);
        for _ in 0..6 {
            schedule.failed("beta", now);
        }

        assert_eq!(
            schedule.due(now + FIRST_RETRY),
            vec!["alpha".to_owned()],
            "the one that just went is due; the one that keeps failing is not"
        );
    }
}
