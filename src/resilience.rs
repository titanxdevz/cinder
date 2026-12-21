//! Source-local consecutive failure tracking with a single recovery probe.
use dashmap::DashMap;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CircuitSnapshot {
    pub state: CircuitState,
    pub consecutive_failures: u32,
}

#[derive(Debug)]
enum Phase {
    Closed,
    Open(Instant),
    HalfOpen,
}

#[derive(Debug)]
struct Inner {
    phase: Phase,
    failures: u32,
}

#[derive(Debug)]
pub struct CircuitBreaker {
    failure_threshold: u32,
    cooldown: Duration,
    inner: Mutex<Inner>,
}

impl CircuitBreaker {
    /// A zero threshold trips on the first failure.
    pub fn new(failure_threshold: u32, cooldown: Duration) -> Self {
        Self {
            failure_threshold: failure_threshold.max(1),
            cooldown,
            inner: Mutex::new(Inner {
                phase: Phase::Closed,
                failures: 0,
            }),
        }
    }

    /// Record exactly one outcome for each admitted request. When probing,
    /// the next reported outcome decides recovery, so drain older requests first.
    pub fn allow_request(&self) -> bool {
        let mut inner = self.inner.lock().unwrap();
        match inner.phase {
            Phase::Closed => true,
            Phase::Open(since) if since.elapsed() >= self.cooldown => {
                inner.phase = Phase::HalfOpen;
                true
            }
            _ => false,
        }
    }

    pub fn record_success(&self) {
        let mut inner = self.inner.lock().unwrap();
        if !matches!(inner.phase, Phase::Open(_)) {
            inner.phase = Phase::Closed;
            inner.failures = 0;
        }
    }

    pub fn record_failure(&self) {
        let mut inner = self.inner.lock().unwrap();
        if matches!(inner.phase, Phase::Open(_)) {
            return;
        }
        inner.failures = inner.failures.saturating_add(1);
        if inner.failures >= self.failure_threshold {
            inner.phase = Phase::Open(Instant::now());
        }
    }

    /// Expiry is observed on admission, so reading state never reserves a probe.
    pub fn snapshot(&self) -> CircuitSnapshot {
        let inner = self.inner.lock().unwrap();
        CircuitSnapshot {
            state: match inner.phase {
                Phase::Closed => CircuitState::Closed,
                Phase::Open(_) => CircuitState::Open,
                Phase::HalfOpen => CircuitState::HalfOpen,
            },
            consecutive_failures: inner.failures,
        }
    }
}

#[derive(Debug)]
pub struct CircuitBreakerRegistry {
    failure_threshold: u32,
    cooldown: Duration,
    sources: DashMap<String, Arc<CircuitBreaker>>,
}

impl CircuitBreakerRegistry {
    pub fn new(failure_threshold: u32, cooldown: Duration) -> Self {
        Self {
            failure_threshold,
            cooldown,
            sources: DashMap::new(),
        }
    }

    pub fn get_or_create(&self, source: &str) -> Arc<CircuitBreaker> {
        if let Some(existing) = self.sources.get(source) {
            return Arc::clone(&existing);
        }
        self.sources
            .entry(source.to_owned())
            .or_insert_with(|| Arc::new(CircuitBreaker::new(self.failure_threshold, self.cooldown)))
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CircuitState::*;

    const DELAY: Duration = Duration::from_secs(60);

    fn expired() -> CircuitBreaker {
        let breaker = CircuitBreaker::new(2, DELAY);
        breaker.record_failure();
        breaker.record_failure();
        breaker.inner.lock().unwrap().phase = Phase::Open(Instant::now() - DELAY);
        breaker
    }

    #[test]
    fn trips_only_on_consecutive_failures_and_ignores_late_results() {
        let b = CircuitBreaker::new(2, DELAY);
        b.record_failure();
        b.record_success();
        b.record_failure();
        assert!(b.allow_request());
        b.record_failure();
        assert!(!b.allow_request());
        b.record_success();
        b.record_failure();
        assert_eq!(
            b.snapshot(),
            CircuitSnapshot {
                state: Open,
                consecutive_failures: 2
            }
        );
    }

    #[test]
    fn expiry_admits_one_probe_and_success_resets_count() {
        let b = expired();
        assert_eq!(b.snapshot().state, Open);
        assert!(b.allow_request());
        assert_eq!(b.snapshot().state, HalfOpen);
        assert!(!b.allow_request());
        b.record_success();
        assert_eq!(
            b.snapshot(),
            CircuitSnapshot {
                state: Closed,
                consecutive_failures: 0
            }
        );
        b.record_failure();
        assert!(b.allow_request());
    }

    #[test]
    fn failed_probe_starts_fresh_cooldown() {
        let b = expired();
        assert!(b.allow_request());
        b.record_failure();
        assert_eq!(b.snapshot().state, Open);
        assert!(!b.allow_request());
    }

    #[test]
    fn registry_shares_only_matching_sources() {
        let r = CircuitBreakerRegistry::new(1, DELAY);
        r.get_or_create("a").record_failure();
        assert!(!r.get_or_create("a").allow_request());
        assert!(r.get_or_create("b").allow_request());
    }
}
