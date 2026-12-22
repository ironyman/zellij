//! When the palette wakes up to do what it does regularly.
//!
//! A timer of Zellij goes off once and cannot be cancelled, and all the palette's pages share one
//! instance. If each timer that went off set the timers of every page, they would multiply, and
//! stay after the page closed. So there is one wake-up at a time: a timer that goes off before it
//! (set earlier, for later than what is needed now) is ignored, and sets no other.

use std::time::{Duration, Instant};

/// How much earlier than asked for something may be done (so that things due at about the same
/// time are done together).
const SLACK: Duration = Duration::from_millis(50);

/// Something done regularly, while it is needed.
#[derive(Debug, Clone, Copy)]
pub struct Regular {
    every: Duration,
    last: Option<Instant>,
}

impl Regular {
    pub fn every(seconds: f64) -> Self {
        Regular {
            every: Duration::from_secs_f64(seconds),
            last: None,
        }
    }
    /// When to do it next: right away if it was not done yet.
    pub fn next(&self, now: Instant) -> Instant {
        self.last.map_or(now, |last| last + self.every)
    }
    /// Whether to do it now, in which case it counts as done.
    pub fn take_due(&mut self, now: Instant) -> bool {
        let due = now + SLACK >= self.next(now);
        if due {
            self.last = Some(now);
        }
        due
    }
}

/// The wake-up that is set.
#[derive(Debug, Default)]
pub struct WakeUp {
    at: Option<Instant>,
}

impl WakeUp {
    /// Asks to wake up at `at`: returns how long to set a timer for, or nothing if the palette
    /// wakes up by then already.
    pub fn ask(&mut self, now: Instant, at: Instant) -> Option<Duration> {
        if self.at.map_or(false, |set| set <= at + SLACK) {
            return None;
        }
        self.at = Some(at);
        Some(at.saturating_duration_since(now))
    }
    /// A timer went off: whether it is the wake-up (rather than one that was replaced).
    pub fn went_off(&mut self, now: Instant) -> bool {
        let is_wake_up = self.at.map_or(false, |at| now + SLACK >= at);
        if is_wake_up {
            self.at = None;
        }
        is_wake_up
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays the palette's timers for `seconds`, with the "Agent status" page open in `open`:
    /// how many timers went off, how many are left, and how often the page and tasks had a turn.
    fn play(seconds: u64, open: std::ops::Range<u64>) -> (usize, usize, usize, usize) {
        let start = Instant::now();
        let (mut page, mut tasks) = (Regular::every(1.0), Regular::every(10.0));
        let mut wake_up = WakeUp::default();
        let mut timers: Vec<Instant> = vec![];
        let (mut went_off, mut pages, mut task_checks) = (0, 0, 0);
        for step in 0..seconds * 10 {
            let now = start + Duration::from_millis(step * 100);
            let shown = open.contains(&(step / 10));
            let due = timers.iter().filter(|at| **at <= now).count();
            timers.retain(|at| *at > now);
            for _ in 0..due {
                went_off += 1;
                if wake_up.went_off(now) {
                    pages += (shown && page.take_due(now)) as usize;
                    task_checks += tasks.take_due(now) as usize;
                }
            }
            // (after every event, like the palette)
            let mut next = tasks.next(now);
            if shown {
                next = next.min(page.next(now));
            }
            if let Some(after) = wake_up.ask(now, next) {
                timers.push(now + after);
            }
        }
        (went_off, timers.len(), pages, task_checks)
    }

    #[test]
    fn timers_do_not_multiply_while_a_page_is_open() {
        let (went_off, left, pages, task_checks) = play(600, 0..600);
        assert!(went_off <= 700, "{} timers went off", went_off);
        assert!(left <= 2, "{} timers left", left);
        assert!((500..=601).contains(&pages), "{} page turns", pages);
        assert!((50..=61).contains(&task_checks), "{} checks", task_checks);
    }

    #[test]
    fn closing_a_page_leaves_no_timers_behind() {
        let (open, ..) = play(100, 5..100);
        let (closed, left, _, task_checks) = play(700, 5..100);
        assert!(closed - open <= 65, "{} timers after it", closed - open);
        assert!(left <= 1, "{} timers left", left);
        assert!(task_checks >= 60, "{} checks", task_checks);
    }

    #[test]
    fn a_page_that_opens_does_not_wait_for_the_timer_that_is_set() {
        let now = Instant::now();
        let mut wake_up = WakeUp::default();
        let secs = Duration::from_secs;
        assert_eq!(wake_up.ask(now, now + secs(10)), Some(secs(10)));
        assert_eq!(wake_up.ask(now, now + secs(10)), None);
        assert_eq!(wake_up.ask(now, now), Some(secs(0)));
        assert!(wake_up.went_off(now));
        // the one for 10 seconds is no longer the wake-up
        assert_eq!(wake_up.ask(now, now + secs(20)), Some(secs(20)));
        assert!(!wake_up.went_off(now + secs(10)));
        assert!(wake_up.went_off(now + secs(20)));
    }
}
