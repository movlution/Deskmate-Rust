//! Confirmed notification removals and their short-lived presentation state.

use super::store::NotifItem;
use std::collections::HashSet;

const EXIT_MS: u64 = 180;
const RESULT_MS: u64 = 3000;
pub(super) const TIMEOUT_MS: u64 = 5000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Removed(usize),
    Partial(usize),
    Unconfirmed,
    Muted,
    Unmuted,
    MuteFailed,
    OpenUnavailable,
}

pub(super) struct Pending {
    pub request: u64,
    pub started: u64,
    pub items: Vec<NotifItem>,
}

#[derive(Default)]
pub(super) struct Feedback {
    pub pending: Option<Pending>,
    result: Option<(Outcome, u64)>,
    exit: Option<(Vec<NotifItem>, u64, u64)>,
}

impl Feedback {
    pub fn begin(&mut self, request: u64, now: u64, items: Vec<NotifItem>) {
        self.result = None;
        self.exit = None;
        self.pending = Some(Pending { request, started: now, items });
    }

    pub fn finish(&mut self, request: u64, seen: Option<&HashSet<u32>>, now: u64, animate: bool) -> bool {
        self.finish_with_pace(request, seen, now, animate, 1.0)
    }

    pub fn finish_with_pace(&mut self, request: u64, seen: Option<&HashSet<u32>>, now: u64, animate: bool, pace: f32) -> bool {
        if self.pending.as_ref().is_none_or(|p| p.request != request) {
            return false;
        }
        let pending = self.pending.take().unwrap();
        let total = pending.items.len();
        let removed: Vec<_> = match seen {
            Some(seen) => pending.items.into_iter().filter(|item| !seen.contains(&item.id)).collect(),
            None => Vec::new(),
        };
        let result = match removed.len() {
            0 => Outcome::Unconfirmed,
            n if n == total => Outcome::Removed(n),
            n => Outcome::Partial(n),
        };
        self.report(result, now);
        self.exit = (animate && !removed.is_empty()).then_some((removed, now, (EXIT_MS as f32 * pace).round() as u64));
        true
    }

    pub fn report(&mut self, result: Outcome, now: u64) {
        self.result = Some((result, now + RESULT_MS));
    }

    pub fn result(&self) -> Option<Outcome> {
        self.result.map(|(value, _)| value)
    }

    pub fn ghosts(&self, now: u64) -> (&[NotifItem], f32) {
        self.exit.as_ref().map_or((&[], 0.0), |(items, from, length)| {
            let progress = (now.saturating_sub(*from) as f32 / *length as f32).clamp(0.0, 1.0);
            (items.as_slice(), (1.0 - progress).powi(2))
        })
    }

    pub fn stop_motion(&mut self) {
        self.exit = None;
    }

    pub fn settle(&mut self, now: u64) {
        if let Some(p) = &self.pending
            && now.saturating_sub(p.started) >= TIMEOUT_MS
        {
            self.finish(p.request, None, now, false);
        }
        if self.exit.as_ref().is_some_and(|(_, from, length)| now.saturating_sub(*from) >= *length) {
            self.stop_motion();
        }
        if self.result.is_some_and(|(_, until)| now >= until) {
            self.result = None;
        }
    }

    pub fn next_tick(&self, now: u64) -> Option<u32> {
        if self.exit.is_some() {
            return Some(16);
        }
        [self.pending.as_ref().map(|p| p.started + TIMEOUT_MS), self.result.map(|(_, until)| until)].into_iter().flatten().min().map(|when| when.saturating_sub(now).max(1) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32) -> NotifItem {
        NotifItem { id, app: "Mail".into(), aumid: String::new(), title: "Hello".into(), body: String::new(), at_ms: 0 }
    }

    #[test]
    fn only_confirmed_exit_uses_motion_pace_not_result_or_request_lifetime() {
        for (pace, duration) in [(1.5,270),(1.0,180),(0.6,108)] {
            let mut f = Feedback::default();
            f.begin(1, 100, vec![item(1)]);
            assert!(f.finish_with_pace(1, Some(&HashSet::new()), 110, true, pace));
            f.settle(110 + duration - 1);
            assert!(!f.ghosts(110+duration-1).0.is_empty());
            f.settle(110 + duration);
            assert!(f.ghosts(110+duration).0.is_empty());
            assert_eq!(f.result(), Some(Outcome::Removed(1)));
            f.settle(110 + RESULT_MS);
            assert_eq!(f.result(), None);
            f.begin(2, 1000, vec![item(2)]);
            f.settle(1000+TIMEOUT_MS-1);
            assert!(f.pending.is_some());
            f.settle(1000+TIMEOUT_MS);
            assert_eq!(f.result(), Some(Outcome::Unconfirmed));
        }
    }

    #[test]
    fn partial_clear_only_animates_confirmed_removals() {
        let mut feedback = Feedback::default();
        feedback.begin(1, 0, vec![item(1), item(2)]);
        assert!(feedback.ghosts(10).0.is_empty());
        assert!(!feedback.finish(2, Some(&HashSet::new()), 20, true));
        assert!(feedback.finish(1, Some(&HashSet::from([2, 3])), 30, true));
        assert_eq!(feedback.result(), Some(Outcome::Partial(1)));
        assert_eq!(feedback.ghosts(50).0.iter().map(|n| n.id).collect::<Vec<_>>(), [1]);
        assert!(feedback.ghosts(120).1 < feedback.ghosts(50).1);
        feedback.settle(210);
        assert!(feedback.ghosts(210).0.is_empty());
    }

    #[test]
    fn reduced_motion_confirms_without_ghosts_and_timeout_never_claims_success() {
        let mut feedback = Feedback::default();
        feedback.begin(1, 0, vec![item(1)]);
        assert!(feedback.finish(1, Some(&HashSet::new()), 10, false));
        assert_eq!(feedback.result(), Some(Outcome::Removed(1)));
        assert!(feedback.ghosts(10).0.is_empty());
        feedback.begin(2, 20, vec![item(2)]);
        feedback.settle(20 + TIMEOUT_MS);
        assert_eq!(feedback.result(), Some(Outcome::Unconfirmed));
        assert!(!feedback.finish(2, Some(&HashSet::new()), 21 + TIMEOUT_MS, true));
    }
}
