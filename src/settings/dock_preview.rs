//! Latest-only, UI-thread Dock metric scrub. Persisted config is not changed
//! until the slider is released.
use std::cell::Cell;
use crate::config::TaskbarCfg;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Metric { Height, Gap }
impl Metric {
    pub(crate) fn from_key(table: &str, key: &str) -> Option<Self> {
        match (table, key) {
            ("taskbar", "height") => Some(Self::Height),
            ("taskbar", "gap") => Some(Self::Gap),
            _ => None,
        }
    }
    pub(crate) fn current(self, cfg: &TaskbarCfg) -> f32 {
        match self { Self::Height => cfg.height_set(), Self::Gap => cfg.gap.clamp(0.0, 24.0) }
    }
    pub(crate) fn apply(self, cfg: &mut TaskbarCfg, value: f32) {
        match self {
            Self::Height => cfg.height = value.clamp(crate::config::DOCK_MIN, crate::config::DOCK_MAX),
            Self::Gap => cfg.gap = value.clamp(0.0, 24.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sample { pub metric: Metric, pub base: f32, pub value: f32 }
impl Sample {
    pub(crate) fn apply(self, cfg: &TaskbarCfg) -> Option<TaskbarCfg> {
        if !self.value.is_finite() || self.metric.current(cfg) != self.base { return None; }
        let mut next = cfg.clone();
        self.metric.apply(&mut next, self.value);
        Some(next)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Request { Preview(Sample), End { reload: bool } }

thread_local! { static PENDING: Cell<Option<Request>> = const { Cell::new(None) }; }
pub(crate) fn queue(request: Request) {
    if PENDING.replace(Some(request)).is_none() { crate::config::watch::wake_dock_preview(); }
}
pub(crate) fn take() -> Option<Request> { PENDING.take() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newest_sample_and_end_replace_older_queued_requests() {
        let sample = |value| Request::Preview(Sample { metric: Metric::Height, base: 34.0, value });
        queue(sample(36.0)); queue(sample(48.0));
        assert_eq!(take(), Some(sample(48.0)));
        queue(sample(60.0)); queue(Request::End { reload: true });
        assert_eq!(take(), Some(Request::End { reload: true }));
        assert_eq!(take(), None);
    }
    #[test]
    fn preview_is_a_copy_and_rejects_stale_or_invalid_values() {
        let mut cfg = TaskbarCfg::default(); cfg.height = 34.0;
        let sample = Sample { metric: Metric::Height, base: 34.0, value: 52.0 };
        assert_eq!(sample.apply(&cfg).unwrap().height, 52.0);
        assert_eq!(cfg.height, 34.0);
        cfg.height = 40.0;
        assert!(sample.apply(&cfg).is_none());
        assert!(Sample { base: 40.0, value: f32::NAN, ..sample }.apply(&cfg).is_none());
    }
}