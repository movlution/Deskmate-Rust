//! Latest-only, UI-thread Dock metric scrub. Persisted config is not changed
//! until the slider is released.
use std::cell::RefCell;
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

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sample { pub metric: Metric, pub base: f32, pub value: f32, pub theme: String }
impl Sample {
    pub(crate) fn apply(&self, cfg: &TaskbarCfg, theme: &str) -> Option<TaskbarCfg> {
        // Same numeric base is insufficient: a different visual profile
        // may deliberately use the identical metric. Do not carry the
        // gesture into that profile.
        if self.theme != theme || !self.value.is_finite() || self.metric.current(cfg) != self.base { return None; }
        let mut next = cfg.clone();
        self.metric.apply(&mut next, self.value);
        Some(next)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Request { Preview(Sample), End { reload: bool, theme: String } }
impl Request {
    pub(crate) fn theme(&self)->&str {
        match self { Self::Preview(s)=>&s.theme, Self::End{theme,..}=>theme }
    }
}

// Coalesce within each exact visual profile; a delayed End from another
// profile cannot overwrite the active profile's newest preview or release.
// A bounded mailbox, drained together at the next UI event.
const MAX_PENDING_PROFILES:usize=16;
thread_local! { static PENDING: RefCell<Vec<Request>> = const { RefCell::new(Vec::new()) }; }
pub(crate) fn queue(request: Request) {
    let wake=PENDING.with_borrow_mut(|p|{
        let wake=p.is_empty();
        p.retain(|old|old.theme()!=request.theme());
        if p.len()>=MAX_PENDING_PROFILES{p.remove(0);}
        p.push(request);
        wake
    });
    if wake {crate::config::watch::wake_dock_preview();}
}
pub(crate) fn take_for_theme(theme:&str)->Option<Request>{
    PENDING.with_borrow_mut(|p|p.drain(..).find(|r|r.theme()==theme))
}
#[cfg(test)]
pub(crate) fn take()->Option<Request>{
    PENDING.with_borrow_mut(|p|{let newest=p.pop();p.clear();newest})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn newest_sample_and_end_replace_older_queued_requests() {
        let sample = |value| Request::Preview(Sample { metric: Metric::Height, base: 34.0, value,theme:"glass".into() });
        queue(sample(36.0)); queue(sample(48.0));
        assert_eq!(take(), Some(sample(48.0)));
        queue(sample(60.0)); queue(Request::End { reload: true,theme:"glass".into() });
        assert_eq!(take(), Some(Request::End { reload: true,theme:"glass".into() }));
        assert_eq!(take(), None);
    }
    #[test]
    fn old_theme_end_cannot_replace_new_theme_sample_or_release(){
        let preview=|theme:&str,value|Request::Preview(Sample{metric:Metric::Height,base:34.0,value,theme:theme.into()});
        let end=|theme:&str,reload|Request::End{reload,theme:theme.into()};
        queue(preview("glass",40.0));
        queue(preview("balatro",52.0));
        queue(end("glass",true));
        assert_eq!(take_for_theme("balatro"),Some(preview("balatro",52.0)));
        assert!(take().is_none());
        queue(preview("balatro",54.0));
        queue(end("balatro",false));
        queue(end("glass",true));
        assert_eq!(take_for_theme("balatro"),Some(end("balatro",false)));
        assert!(take().is_none());
    }
    #[test]
    fn preview_is_a_copy_and_rejects_stale_or_invalid_values() {
        let mut cfg = TaskbarCfg::default(); cfg.height = 34.0;
        let sample = Sample { metric: Metric::Height, base: 34.0, value: 52.0,theme:"glass".into() };
        assert_eq!(sample.apply(&cfg,"glass").unwrap().height, 52.0);
        assert!(sample.apply(&cfg,"balatro").is_none(),"equal metric on a different theme is stale");
        assert_eq!(cfg.height, 34.0);
        cfg.height = 40.0;
        assert!(sample.apply(&cfg,"glass").is_none());
        assert!(Sample { base: 40.0, value: f32::NAN, ..sample }.apply(&cfg,"glass").is_none());
    }
}