//! Editable launcher metadata. It never runs code, contacts a site, or reads the clipboard.
use serde::{Deserialize, Serialize};

use super::{LINKS, Link};
use crate::config::Rgba;

pub const MAX_CUSTOM: usize = 7;
pub const IDS: [&str; 14] = ["chatgpt", "claude", "gemini", "perplexity", "copilot", "grok", "deepseek", "meta", "mistral", "qwen", "kimi", "notebooklm", "poe", "huggingchat"];

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AiCfg {
    pub hidden: Vec<String>,
    pub apps: Vec<Site>,
    pub order: Vec<String>,
}
impl std::fmt::Debug for AiCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiCfg").field("sites", &self.apps.len()).field("hidden", &self.hidden.len()).field("ordered", &self.order.len()).finish()
    }
}
#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Site {
    pub name: String,
    pub target: String,
}
impl std::fmt::Debug for Site {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Site(..)")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Key {
    Builtin(usize),
    Site(String),
}
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Builtin(i) => write!(f, "Builtin({i})"),
            Self::Site(_) => f.write_str("Site(..)"),
        }
    }
}
impl Key {
    pub fn tag(&self) -> String {
        match self {
            Self::Builtin(i) => IDS.get(*i).copied().unwrap_or("").into(),
            Self::Site(url) => format!("app:{url}"),
        }
    }
}

pub fn allowed(url: &str) -> bool {
    url.starts_with("https://") && crate::notes::markdown::safe_web_url(url)
}
pub fn good_name(s: &str) -> bool {
    !s.trim().is_empty()
        && s.trim() == s
        && s.chars().count() <= 24
        && !s.chars().any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{200e}'|'\u{200f}'|'\u{061c}'))
}

pub enum Face<'a> {
    Brand(&'static Link),
    Site(&'a Site),
}
impl<'a> Face<'a> {
    pub fn name(&self) -> &str {
        match self {
            Self::Brand(l) => l.name,
            Self::Site(s) => &s.name,
        }
    }
    pub fn url(&self) -> &str {
        match self {
            Self::Brand(l) => l.url,
            Self::Site(s) => &s.target,
        }
    }
}
impl AiCfg {
    fn bounded(&self) -> bool {
        self.apps.len() <= MAX_CUSTOM && self.hidden.len() <= 64 && self.order.len() <= 64
    }
    pub fn face(&self, k: &Key) -> Option<Face<'_>> {
        match k {
            Key::Builtin(i) => LINKS.get(*i).map(Face::Brand),
            Key::Site(url) => self.apps.iter().take(MAX_CUSTOM).find(|s| s.target == *url && allowed(&s.target) && good_name(&s.name)).map(Face::Site),
        }
    }
    pub fn shown(&self, k: &Key) -> bool {
        let tag = k.tag();
        !self.hidden.iter().take(64).any(|s| *s == tag)
    }
    pub fn all(&self) -> Vec<Key> {
        let mut keys: Vec<_> = (0..LINKS.len()).map(Key::Builtin).collect();
        for site in self.apps.iter().take(MAX_CUSTOM) {
            let k = Key::Site(site.target.clone());
            if !keys.contains(&k) && self.face(&k).is_some() {
                keys.push(k);
            }
        }
        keys.sort_by_cached_key(|k| {
            let tag = k.tag();
            self.order.iter().take(64).position(|s| *s == tag).unwrap_or(usize::MAX)
        });
        keys
    }
    pub fn toggle(&mut self, k: &Key) -> bool {
        if !self.bounded() || self.face(k).is_none() {
            return false;
        }
        let tag = k.tag();
        if self.shown(k) {
            if self.hidden.len() >= 64 {
                return false;
            };
            self.hidden.push(tag)
        } else {
            self.hidden.retain(|s| s != &tag)
        }
        true
    }
    pub fn shift(&mut self, k: &Key, forward: bool) -> bool {
        if !self.bounded() {
            return false;
        }
        let mut all = self.all();
        let Some(i) = all.iter().position(|x| x == k) else { return false };
        let j = if forward {
            i + 1
        } else {
            let Some(j) = i.checked_sub(1) else { return false };
            j
        };
        if j >= all.len() {
            return false;
        }
        all.swap(i, j);
        let mut order: Vec<String> = all.iter().map(Key::tag).collect();
        // Retain unrecognised entries from manual config instead of discarding them.
        for s in &self.order {
            if !order.contains(s) {
                order.push(s.clone())
            }
        }
        if order.len() > 64 {
            return false;
        }
        self.order = order;
        true
    }
    pub fn add(&mut self, name: &str, target: &str) -> bool {
        if !self.bounded()
            || self.apps.len() >= MAX_CUSTOM
            || !good_name(name)
            || !allowed(target)
            || self.apps.iter().any(|s| s.target == target)
            || LINKS.iter().any(|l| l.url == target)
        {
            return false;
        }
        self.apps.push(Site { name: name.to_owned(), target: target.to_owned() });
        true
    }
    pub fn remove(&mut self, k: &Key) -> bool {
        let Key::Site(url) = k else { return false };
        if !self.bounded() || self.face(k).is_none() {
            return false;
        }
        self.apps.retain(|s| &s.target != url);
        let tag = k.tag();
        self.hidden.retain(|s| s != &tag);
        self.order.retain(|s| s != &tag);
        true
    }
}
pub fn swatch(url: &str) -> Rgba {
    const SW: [Rgba; 5] = [Rgba(87, 108, 180, 255), Rgba(59, 128, 122, 255), Rgba(148, 93, 155, 255), Rgba(149, 100, 61, 255), Rgba(96, 112, 147, 255)];
    let mut seed = 0usize;
    for b in url.bytes() {
        seed = seed.wrapping_mul(31).wrapping_add(b as usize)
    }
    SW[seed % SW.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn safe_sites_are_exact_stable_and_may_be_hidden_without_losing_order() {
        let mut c = AiCfg::default();
        let old = c.all();
        assert_eq!(old.len(), 14);
        for bad in ["http://example.org/", "file:///x", "shell:AppsFolder", "https://me@example.org/", "https://a.test\\x", "C:\\x.exe"] {
            assert!(!c.add("X", bad));
        }
        assert!(!c.add("bad\u{202e}name", "https://example.org"));
        assert!(c.add("One", "https://example.org/A"));
        assert!(c.add("Two", "https://example.org/a"));
        let k = Key::Site("https://example.org/A".into());
        assert!(c.shift(&k, false));
        assert_eq!(c.all()[13], k);
        assert!(c.toggle(&k));
        assert!(!c.shown(&k));
        assert!(c.toggle(&k));
        assert_eq!(c.all()[13], k);
        assert!(c.remove(&k));
        assert!(c.face(&k).is_none());
        assert!(c.face(&Key::Site("https://example.org/a".into())).is_some());
        assert!(!c.remove(&old[0]));
        assert!(c.face(&Key::Builtin(usize::MAX)).is_none());
    }
}
