//! Decides what the screen shows and when the page is opened again. No I/O, time is passed in.
use std::time::Duration;

const RETRY_SECONDS: [u64; 5] = [2, 5, 10, 30, 60];
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    /// No page configured.
    None,
    Connecting,
    /// The page is on screen.
    Ok,
    Unreachable(String),
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Pass,
    Fail(String),
}

#[derive(Debug)]
pub struct Page {
    pub state: State,
    failures: usize,
    next: Option<Duration>,
    /// When the page was requested, until it answers.
    opened: Option<Duration>,
    online: bool,
}

/// Judges the response to a page request.
pub fn judge(error: Option<&str>, status: Option<u64>) -> Verdict {
    match (error, status) {
        (Some(error), _) => Verdict::Fail(error.to_string()),
        (None, Some(status)) if status >= 500 => Verdict::Fail(format!("HTTP {status}")),
        _ => Verdict::Pass,
    }
}

impl Page {
    pub fn new(configured: bool, online: bool) -> Self {
        Page {
            state: if configured { State::Connecting } else { State::None },
            failures: 0,
            next: configured.then_some(Duration::ZERO),
            opened: None,
            online,
        }
    }
    /// True when the page has to be opened now.
    pub fn due(&mut self, now: Duration) -> bool {
        if self.opened.is_some_and(|at| now >= at + ANSWER_TIMEOUT) {
            self.failed("TimedOut".into(), now);
        }
        let due = self.next.is_some_and(|at| at <= now);
        if due {
            self.next = None;
            self.opened = Some(now);
        }
        due
    }
    pub fn loaded(&mut self) {
        self.state = State::Ok;
        self.failures = 0;
        self.next = None;
        self.opened = None;
    }
    /// The page could not be opened. A page that is already on screen stays there.
    pub fn failed(&mut self, error: String, now: Duration) {
        let wait = RETRY_SECONDS[self.failures.min(RETRY_SECONDS.len() - 1)];
        self.failures += 1;
        self.next = Some(now + Duration::from_secs(wait));
        self.opened = None;
        if self.state != State::Ok {
            self.state = State::Unreachable(error);
        }
    }
    /// The page is gone (crash, browser error page) and has to be opened from scratch.
    pub fn lost(&mut self, now: Duration, wait: Duration) {
        if self.state != State::None {
            self.state = State::Connecting;
            self.next = Some(now + wait);
            self.opened = None;
        }
    }
    /// Ends the waiting time after a failure.
    pub fn retry(&mut self, now: Duration) {
        if self.next.is_some() {
            self.next = Some(now);
        }
    }
    pub fn network(&mut self, online: bool, now: Duration) {
        if online && !self.online {
            self.retry(now);
        }
        self.online = online;
    }
    pub fn seconds_left(&self, now: Duration) -> Option<u64> {
        self.next.map(|at| at.saturating_sub(now).as_millis().div_ceil(1000) as u64)
    }
    /// The page was requested and has not answered yet.
    pub fn is_opening(&self) -> bool {
        self.opened.is_some()
    }
    pub fn online(&self) -> bool {
        self.online
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn judges_responses() {
        assert_eq!(judge(None, Some(200)), Verdict::Pass);
        assert_eq!(judge(None, Some(302)), Verdict::Pass);
        assert_eq!(judge(None, Some(404)), Verdict::Pass);
        assert_eq!(judge(None, Some(503)), Verdict::Fail("HTTP 503".into()));
        assert_eq!(judge(Some("NameNotResolved"), None), Verdict::Fail("NameNotResolved".into()));
    }

    #[test]
    fn without_a_page_nothing_is_opened() {
        let mut p = Page::new(false, true);
        assert_eq!(p.state, State::None);
        assert!(!p.due(s(0)));
        p.network(false, s(1));
        p.network(true, s(2));
        assert!(!p.due(s(100)));
    }

    #[test]
    fn opens_once_and_then_waits_for_the_result() {
        let mut p = Page::new(true, true);
        assert_eq!(p.state, State::Connecting);
        assert!(p.due(s(0)));
        assert!(!p.due(s(1)));
        p.loaded();
        assert_eq!(p.state, State::Ok);
        assert!(!p.due(s(1000)));
    }

    #[test]
    fn retries_after_2_5_10_30_and_then_every_60_seconds() {
        let mut p = Page::new(true, true);
        assert!(p.due(s(0)));
        let mut now = 0;
        for wait in [2, 5, 10, 30, 60, 60] {
            p.failed("x".into(), s(now));
            assert_eq!(p.state, State::Unreachable("x".into()));
            assert_eq!(p.seconds_left(s(now)), Some(wait));
            assert!(!p.due(s(now + wait - 1)));
            now += wait;
            assert!(p.due(s(now)));
        }
        p.loaded();
        p.lost(s(now), s(0));
        assert!(p.due(s(now)));
        p.failed("x".into(), s(now));
        assert_eq!(p.seconds_left(s(now)), Some(2), "a success resets the waiting time");
    }

    #[test]
    fn returning_network_retries_at_once() {
        let mut p = Page::new(true, false);
        assert!(p.due(s(0)));
        for _ in 0..5 {
            p.failed("InternetDisconnected".into(), s(0));
        }
        assert!(!p.due(s(1)));
        p.network(true, s(3));
        assert!(p.due(s(3)));
    }

    #[test]
    fn a_running_page_survives_a_failed_reload_and_is_retried() {
        let mut p = Page::new(true, true);
        assert!(p.due(s(0)));
        p.loaded();
        p.failed("ConnectionRefused".into(), s(10));
        assert_eq!(p.state, State::Ok);
        assert!(!p.due(s(11)));
        assert!(p.due(s(12)));
        p.failed("ConnectionRefused".into(), s(12));
        assert_eq!(p.state, State::Ok);
        assert!(p.due(s(17)));
    }

    #[test]
    fn a_server_that_never_answers_counts_as_failed() {
        let mut p = Page::new(true, true);
        assert!(p.due(s(0)));
        assert!(!p.due(s(59)));
        assert_eq!(p.state, State::Connecting);
        assert!(!p.due(s(60)));
        assert_eq!(p.state, State::Unreachable("TimedOut".into()));
        assert!(p.due(s(62)));
    }

    #[test]
    fn a_lost_page_is_opened_again_after_the_wait() {
        let mut p = Page::new(true, true);
        assert!(p.due(s(0)));
        p.loaded();
        p.lost(s(10), s(1));
        assert_eq!(p.state, State::Connecting);
        assert!(!p.due(s(10)));
        assert!(p.due(s(11)));
    }
}
