//! The result of a service check, its bounded in-memory history, and the next check.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const MAX_SERVICES: usize = 8;
pub const HISTORY: usize = 12;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub services: Vec<Service>,
}
impl Settings {
    pub fn repair(&mut self) {
        self.services.truncate(MAX_SERVICES);
        for service in &mut self.services {
            service.interval = service.interval.clamp(30, 3600);
            service.timeout = service.timeout.clamp(1, 10);
            service.expected = service.expected.clamp(200, 599);
            service.latency = service.latency.clamp(50, 10_000);
            if endpoint(&service.url, true).is_none() {
                service.url.clear();
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Service {
    pub name: String,
    pub url: String,
    pub allow_http: bool,
    pub interval: u32,
    pub timeout: u32,
    pub expected: u16,
    pub latency: u32,
    pub notify: bool,
    pub paused: bool,
}
impl Default for Service {
    fn default() -> Self {
        Self { name: String::new(), url: String::new(), allow_http: false, interval: 60, timeout: 5, expected: 200, latency: 750, notify: false, paused: false }
    }
}
impl Service {
    pub fn checks(&self) -> bool {
        !self.paused && endpoint(&self.url, self.allow_http).is_some()
    }
}

/// An explicit URL without a query, fragment, or credentials. WinHTTP validates the full address before connecting.
pub fn endpoint(url: &str, allow_http: bool) -> Option<&str> {
    if url.len() > 2048 || url.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '\\')) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "https" && !(scheme == "http" && allow_http) {
        return None;
    }
    let host = rest.split('/').next()?;
    (!host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))).then_some(url)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Healthy,
    Degraded,
    Unavailable,
    Unknown,
    Paused,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Http(u16),
    Offline,
    Timeout,
    Tls,
    NoResponse,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Response(u16, u32),
    Timeout,
    Tls,
    NoResponse,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Check {
    pub at: i64,
    pub state: State,
    pub millis: Option<u32>,
    pub fault: Option<Fault>,
}
impl Check {
    pub fn new(at: i64, service: &Service, result: Outcome, online: bool) -> Self {
        use Outcome as O;
        use State as S;
        let (state, millis, fault) = match result {
            O::Response(code, ms) if code != service.expected => (S::Unavailable, Some(ms), Some(Fault::Http(code))),
            O::Response(_, ms) if ms > service.latency => (S::Degraded, Some(ms), None),
            O::Response(_, ms) => (S::Healthy, Some(ms), None),
            O::Tls => (S::Unknown, None, Some(Fault::Tls)),
            _ if !online => (S::Unknown, None, Some(Fault::Offline)),
            O::Timeout => (S::Unavailable, None, Some(Fault::Timeout)),
            O::NoResponse => (S::Unavailable, None, Some(Fault::NoResponse)),
        };
        Self { at, state, millis, fault }
    }
}

#[derive(Clone, Debug, Default)]
pub struct History {
    pub checks: VecDeque<Check>,
    next: Option<Instant>,
    last: Option<Instant>,
    failures: u32,
    last_known: Option<State>,
}
impl History {
    pub fn due(&self, now: Instant) -> Instant {
        self.next.unwrap_or(now)
    }
    pub fn refresh(&mut self, now: Instant) {
        if self.last.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(5)) {
            self.next = Some(now);
        }
    }
    /// Report a new problem once, and let a known recovery rearm the notice.
    pub fn record(&mut self, now: Instant, check: Check, interval: u32) -> bool {
        let failure = matches!(check.state, State::Unavailable | State::Unknown);
        self.failures = if failure { (self.failures + 1).min(3) } else { 0 };
        self.last = Some(now);
        self.next = Some(now + Duration::from_secs((u64::from(interval) << self.failures).min(3600)));
        let trouble = matches!(check.state, State::Degraded | State::Unavailable) && self.last_known != Some(check.state);
        if check.state != State::Unknown {
            self.last_known = Some(check.state);
        }
        if self.checks.len() == HISTORY {
            self.checks.pop_front();
        }
        self.checks.push_back(check);
        trouble
    }
}

pub fn keep_history(old: &[Service], new: &[Service], history: Vec<History>) -> Vec<History> {
    let mut left: Vec<_> = old.iter().zip(history).collect();
    new.iter()
        .map(|service| {
            let index = left.iter().position(|(old, _)| *old == service).or_else(|| {
                left.iter().position(|(old, _)| {
                    old.name == service.name && old.url == service.url && old.expected == service.expected && old.latency == service.latency && old.allow_http == service.allow_http
                })
            });
            let Some(index) = index else { return History::default() };
            let (old, mut history) = left.remove(index);
            if old.interval != service.interval || old.paused != service.paused {
                history.next = None;
            }
            history
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_endpoints_without_credentials_are_allowed() {
        for url in ["https://example.test/health", "https://[::1]:8443/check", "https://example.test", "https://localhost:443/ready"] {
            assert_eq!(endpoint(url, false), Some(url));
        }
        for url in
            ["https://user:secret@example.test", "https://example.test?token=secret", "https://example.test/check#secret", "https:///example.test", "ftp://example.test", "https://exa mple.test"]
        {
            assert_eq!(endpoint(url, true), None, "{url}");
        }
        assert_eq!(endpoint("http://localhost:8080", false), None);
        assert!(endpoint("http://localhost:8080", true).is_some());
    }

    #[test]
    fn online_and_endpoint_failures_are_distinct() {
        let service = Service::default();
        let check = |result, online| Check::new(1, &service, result, online);
        assert_eq!(check(Outcome::Response(200, 20), false).state, State::Healthy);
        assert_eq!(check(Outcome::Response(200, 1000), true).state, State::Degraded);
        assert_eq!(check(Outcome::Response(302, 20), true).fault, Some(Fault::Http(302)));
        assert_eq!(check(Outcome::Timeout, true).state, State::Unavailable);
        assert_eq!(check(Outcome::Timeout, false).fault, Some(Fault::Offline));
        assert_eq!(check(Outcome::Tls, true).state, State::Unknown);
    }

    #[test]
    fn history_caps_backoff_and_notices() {
        let service = Service::default();
        let down = Check::new(1, &service, Outcome::Timeout, true);
        let up = Check::new(2, &service, Outcome::Response(200, 20), true);
        let offline = Check::new(3, &service, Outcome::NoResponse, false);
        let mut h = History::default();
        let now = Instant::now();
        assert!(h.record(now, down, 60));
        assert_eq!(h.due(now) - now, Duration::from_secs(120));
        h.refresh(now + Duration::from_secs(2));
        assert!(h.due(now) > now + Duration::from_secs(2));
        h.refresh(now + Duration::from_secs(5));
        assert_eq!(h.due(now) - now, Duration::from_secs(5));
        assert!(!h.record(now, offline, 60));
        for _ in 0..20 {
            assert!(!h.record(now, down, 60));
        }
        assert_eq!(h.due(now) - now, Duration::from_secs(480));
        assert_eq!(h.checks.len(), HISTORY);
        assert!(!h.record(now, up, 60));
        assert_eq!(h.due(now) - now, Duration::from_secs(60));
        assert!(h.record(now, down, 60));
    }

    #[test]
    fn histories_follow_services_that_share_an_endpoint() {
        let first = Service { name: "One".into(), url: "https://example.test".into(), ..Service::default() };
        let second = Service { name: "Two".into(), ..first.clone() };
        let now = Instant::now();
        let mut one = History::default();
        let mut two = History::default();
        one.record(now, Check::new(1, &first, Outcome::Response(200, 20), true), first.interval);
        two.record(now, Check::new(2, &second, Outcome::Response(200, 40), true), second.interval);
        let edited = Service { interval: 120, ..second.clone() };
        let kept = keep_history(&[first, second], &[edited], vec![one, two]);
        assert_eq!(kept[0].checks.back().unwrap().millis, Some(40));
        assert_eq!(kept[0].due(now), now);
    }
}
