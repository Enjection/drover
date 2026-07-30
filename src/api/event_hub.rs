use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct EventHub {
    inner: std::sync::Arc<std::sync::Mutex<EventHubState>>,
    /// How many live subscriptions are watching workspace git state.
    ///
    /// Some git facts (upstream ahead/behind) cost a subprocess per repository,
    /// so the server only refreshes them while something is watching. The hub
    /// is already shared between the API server and the app, which makes it the
    /// natural place to carry that interest across the two.
    git_watchers: Arc<AtomicUsize>,
}

/// Registers interest in workspace git state for as long as it is held.
///
/// Interest is released on drop, so a subscription that goes away with its
/// connection cannot leak demand and leave the server refreshing git forever.
pub struct GitWatchGuard {
    watchers: Arc<AtomicUsize>,
}

impl Drop for GitWatchGuard {
    fn drop(&mut self) {
        self.watchers.fetch_sub(1, Ordering::Release);
    }
}

impl std::fmt::Debug for GitWatchGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitWatchGuard").finish()
    }
}

#[derive(Default)]
struct EventHubState {
    next_sequence: u64,
    events: Vec<(u64, crate::api::schema::EventEnvelope)>,
}

impl EventHub {
    const MAX_EVENTS: usize = 512;

    pub fn push(&self, event: crate::api::schema::EventEnvelope) {
        let Ok(mut state) = self.inner.lock() else {
            return;
        };
        state.next_sequence += 1;
        let sequence = state.next_sequence;
        state.events.push((sequence, event));
        let overflow = state.events.len().saturating_sub(Self::MAX_EVENTS);
        if overflow > 0 {
            state.events.drain(0..overflow);
        }
    }

    pub fn events_after(&self, sequence: u64) -> Vec<(u64, crate::api::schema::EventEnvelope)> {
        let Ok(state) = self.inner.lock() else {
            return Vec::new();
        };
        state
            .events
            .iter()
            .filter(|(event_sequence, _)| *event_sequence > sequence)
            .cloned()
            .collect()
    }

    pub fn current_sequence(&self) -> u64 {
        let Ok(state) = self.inner.lock() else {
            return 0;
        };
        state.next_sequence
    }

    /// Declares interest in workspace git state until the guard is dropped.
    pub fn watch_git(&self) -> GitWatchGuard {
        self.git_watchers.fetch_add(1, Ordering::AcqRel);
        GitWatchGuard {
            watchers: Arc::clone(&self.git_watchers),
        }
    }

    /// Whether anything currently wants workspace git state kept fresh.
    pub fn git_is_watched(&self) -> bool {
        self.git_watchers.load(Ordering::Acquire) > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_interest_is_released_when_the_watcher_goes_away() {
        let hub = EventHub::default();
        assert!(!hub.git_is_watched());

        let first = hub.watch_git();
        assert!(hub.git_is_watched());

        let second = hub.watch_git();
        drop(first);
        assert!(
            hub.git_is_watched(),
            "a remaining watcher must keep interest alive"
        );

        drop(second);
        assert!(
            !hub.git_is_watched(),
            "interest must not outlive its last watcher"
        );
    }

    #[test]
    fn git_interest_is_shared_across_hub_clones() {
        let hub = EventHub::default();
        let clone = hub.clone();
        let guard = clone.watch_git();
        assert!(
            hub.git_is_watched(),
            "the app sees interest declared through the api server's handle"
        );
        drop(guard);
        assert!(!hub.git_is_watched());
    }
}
