//! The notifications Windows currently holds, grouped by app.

use std::collections::{HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

#[derive(Clone, Debug, PartialEq)]
pub struct NotifItem {
    pub id: u32,
    pub aumid: String,
    pub app: String,
    pub title: String,
    pub body: String,
    pub at_ms: i64,
}

/// Identity of the exact rendered card; a reused numeric ID cannot inherit
/// an old press, keyboard focus or accessibility action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotifKey {
    pub id: u32,
    pub at_ms: i64,
    fingerprint: u64,
}
impl NotifItem {
    pub fn key(&self) -> NotifKey {
        let mut h = DefaultHasher::new();
        (&self.aumid, &self.app, &self.title, &self.body).hash(&mut h);
        NotifKey { id: self.id, at_ms: self.at_ms, fingerprint: h.finish() }
    }
}
#[derive(Default)]
pub struct NotifStore {
    pub items: Vec<NotifItem>,
}

impl NotifStore {
    /// Adds or refreshes an item; true when Windows had not shown it before.
    pub fn upsert(&mut self, n: NotifItem) -> bool {
        match self.items.iter_mut().find(|i| i.id == n.id) {
            Some(i) => {
                *i = n;
                false
            }
            None => {
                self.items.push(n);
                true
            }
        }
    }

    /// Empties the list, returning the ids that were in it.
    #[cfg(test)]
    pub fn clear(&mut self) -> Vec<u32> {
        self.items.drain(..).map(|i| i.id).collect()
    }

    /// Items per app, newest first; apps ordered by their newest item.
    #[cfg(test)]
    pub fn grouped(&self) -> Vec<(String, Vec<&NotifItem>)> {
        group_items(self.items.iter())
    }

    /// Drops items Windows no longer has (dismissed elsewhere).
    pub fn sync(&mut self, current_ids: &HashSet<u32>) {
        self.items.retain(|i| current_ids.contains(&i.id));
    }
}

pub fn sort_newest(items: &mut [NotifItem]) {
    items.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then(b.id.cmp(&a.id)));
}

pub(super) fn group_items<'a>(items: impl Iterator<Item = &'a NotifItem>) -> Vec<(String, Vec<&'a NotifItem>)> {
    let mut sorted: Vec<&NotifItem> = items.collect();
    sorted.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then(b.id.cmp(&a.id)));
    let mut out: Vec<(String, Vec<&NotifItem>)> = Vec::new();
    for i in sorted {
        match out.iter_mut().find(|(app, items)| *app == i.app && items[0].aumid.eq_ignore_ascii_case(&i.aumid)) {
            Some((_, v)) => v.push(i),
            None => out.push((i.app.clone(), vec![i])),
        }
    }
    out
}

/// The muted list with `app` added (unless it is already there).
pub fn muted_with(muted: &[String], app: &str) -> Vec<String> {
    let mut out = muted.to_vec();
    if !is_muted(app, muted) {
        out.push(app.to_string());
    }
    out
}

/// The muted list with `app` removed (case-insensitive).
pub fn unmuted_without(muted: &[String], app: &str) -> Vec<String> {
    muted.iter().filter(|m| !m.eq_ignore_ascii_case(app)).cloned().collect()
}

/// Whether notifications from `app` are muted (exact name, any case).
pub fn is_muted(app: &str, muted: &[String]) -> bool {
    muted.iter().any(|m| m.eq_ignore_ascii_case(app))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(id: u32, app: &str, at: i64) -> NotifItem {
        NotifItem { id, aumid: format!("{app}.id"), app: app.into(), title: format!("t{id}"), body: String::new(), at_ms: at }
    }

    #[test]
    fn upsert_reports_new_only_once() {
        let mut s = NotifStore::default();
        assert!(s.upsert(n(1, "Mail", 10)));
        assert!(!s.upsert(n(1, "Mail", 10)));
        assert_eq!(s.items.len(), 1);
    }

    #[test]
    fn grouped_orders_apps_by_newest() {
        let mut s = NotifStore::default();
        for x in [n(1, "Mail", 10), n(2, "Chat", 30), n(3, "Mail", 20)] {
            s.upsert(x);
        }
        let g = s.grouped();
        assert_eq!(g.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(), ["Chat", "Mail"]);
        assert_eq!(g[1].1.iter().map(|i| i.id).collect::<Vec<_>>(), [3, 1]);
    }

    #[test]
    fn same_app_name_does_not_merge_different_senders() {
        let mut s = NotifStore::default();
        s.upsert(NotifItem { aumid: "Browser.One".into(), ..n(1, "Browser", 1) });
        s.upsert(NotifItem { aumid: "Browser.Two".into(), ..n(2, "Browser", 2) });
        s.upsert(NotifItem { aumid: "browser.two".into(), ..n(3, "Browser", 3) });
        let groups = s.grouped();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].1.iter().map(|i| i.id).collect::<Vec<_>>(), [3, 2]);
        assert_eq!(groups[1].1[0].id, 1);
    }

    #[test]
    fn sync_drops_missing() {
        let mut s = NotifStore::default();
        s.upsert(n(1, "Mail", 10));
        s.upsert(n(2, "Mail", 20));
        s.sync(&HashSet::from([2]));
        assert_eq!(s.items.iter().map(|i| i.id).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn clear_returns_every_id() {
        let mut s = NotifStore::default();
        s.upsert(n(1, "Mail", 10));
        s.upsert(n(2, "Chat", 20));
        let mut ids = s.clear();
        ids.sort();
        assert_eq!(ids, [1, 2]);
        assert!(s.items.is_empty());
    }

    #[test]
    fn muting_adds_an_app_once() {
        let m = muted_with(&["Mail".to_string()], "mail");
        assert_eq!(m, ["Mail"]);
        assert_eq!(muted_with(&m, "Teams"), ["Mail", "Teams"]);
    }

    #[test]
    fn muted_match_is_case_insensitive() {
        let muted = ["WhatsApp".to_string()];
        assert!(is_muted("whatsapp", &muted));
        assert!(!is_muted("WhatsApp Beta", &muted));
        assert!(unmuted_without(&muted, "WHATSAPP").is_empty());
        assert_eq!(unmuted_without(&["Mail".into(), "Teams".into()], "mail"), ["Teams"]);
    }

    #[test]
    fn sort_newest_orders_by_timestamp_then_id_descending() {
        let mut items = vec![n(1, "A", 10), n(3, "B", 20), n(2, "C", 20)];
        sort_newest(&mut items);
        assert_eq!(items.iter().map(|i| i.id).collect::<Vec<_>>(), [3, 2, 1]);
    }
}
