//! Filtering, ordering and expansion for the Task Manager tables.
//! A row borrows its sample so painting and keyboard navigation see the same order.

use std::cmp::Ordering;
use std::collections::HashSet;

use super::calc::{ProcEntry, ProcessCategory, ProcessFilter, ProcessGroup, SortCol, SortDir};

/// Preserve the tables' ASCII case folding without allocating two lowercase
/// strings for every comparison. All non-ASCII bytes retain their order.
pub(super) fn name_order(a: &str, b: &str) -> Ordering {
    a.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

pub(super) fn contains(value: &str, query: &str) -> bool {
    query.is_empty() || value.as_bytes().windows(query.len()).any(|part| part.eq_ignore_ascii_case(query.as_bytes()))
}

pub(super) fn pid_matches(pid: u32, query: &str) -> bool {
    query.bytes().all(|b| b.is_ascii_digit()) && pid.to_string().contains(query)
}

#[derive(Clone, Copy)]
pub(super) enum ProcessRow<'a> {
    Section(&'static str, usize),
    Group(&'a ProcessGroup),
    Process { entry: &'a ProcEntry, indented: bool },
}

impl ProcessRow<'_> {
    pub(super) fn key(&self) -> Option<String> {
        match self {
            Self::Section(..) => None,
            Self::Group(group) => Some(group.key.clone()),
            Self::Process { entry, .. } => Some(format!("pid:{}", entry.id.pid)),
        }
    }
}

pub(super) struct ProcessView<'a> {
    pub query: &'a str,
    pub grouped: bool,
    pub filter: ProcessFilter,
    pub col: SortCol,
    pub dir: SortDir,
    pub expanded: &'a HashSet<String>,
}

impl ProcessView<'_> {
    pub(super) fn rows<'a>(&self, groups: &'a [ProcessGroup], details: &'a [ProcEntry]) -> Vec<ProcessRow<'a>> {
        if !self.grouped {
            return filter_and_sort_details(details, self.query, self.col, self.dir)
                .into_iter()
                .map(|entry| ProcessRow::Process { entry, indented: false })
                .collect();
        }

        let groups = filter_and_sort_groups(groups, self.query, self.filter, self.col, self.dir);
        let mut rows = Vec::with_capacity(groups.len());
        let sections = self.filter == ProcessFilter::All && self.query.trim().is_empty() && self.col == SortCol::Name;
        if sections {
            for category in [ProcessCategory::App, ProcessCategory::Background, ProcessCategory::Windows] {
                let matching = groups.iter().copied().filter(|g| g.category == category);
                let count = matching.clone().count();
                if count > 0 {
                    rows.push(ProcessRow::Section(category.label_key(), count));
                    for group in matching {
                        self.push_group(&mut rows, group);
                    }
                }
            }
        } else {
            for group in groups {
                self.push_group(&mut rows, group);
            }
        }
        rows
    }

    fn push_group<'a>(&self, rows: &mut Vec<ProcessRow<'a>>, group: &'a ProcessGroup) {
        rows.push(ProcessRow::Group(group));
        if group.children.len() > 1 && self.expanded.contains(&group.key) {
            rows.extend(group.children.iter().map(|entry| ProcessRow::Process { entry, indented: true }));
        }
    }
}

fn filter_and_sort_groups<'a>(
    groups: &'a [ProcessGroup],
    query: &str,
    filter: ProcessFilter,
    col: SortCol,
    dir: SortDir,
) -> Vec<&'a ProcessGroup> {
    let q = query.trim();
    let mut out: Vec<&'a ProcessGroup> = groups
        .iter()
        .filter(|g| {
            let cat_ok = match filter {
                ProcessFilter::All => true,
                ProcessFilter::Apps => g.category == ProcessCategory::App,
                ProcessFilter::Background => g.category == ProcessCategory::Background,
                ProcessFilter::Windows => g.category == ProcessCategory::Windows,
                ProcessFilter::HighUsage => g.cpu >= 5.0 || g.mem >= 256 * 1024 * 1024 || g.disk_bps >= 1024 * 1024 || g.gpu >= 5.0,
            };
            if !cat_ok {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            contains(&g.display, q)
                || g.company.as_deref().is_some_and(|c| contains(c, q))
                || g.children.iter().any(|c| contains(&c.image, q) || pid_matches(c.id.pid, q))
        })
        .collect();

    out.sort_by(|a, b| {
        let ord = match col {
            SortCol::Name => name_order(&a.display, &b.display),
            SortCol::Status => (a.status as u8).cmp(&(b.status as u8)),
            SortCol::Cpu => a.cpu.total_cmp(&b.cpu),
            SortCol::Memory => a.mem.cmp(&b.mem),
            SortCol::Disk => a.disk_bps.cmp(&b.disk_bps),
            SortCol::Gpu => a.gpu.total_cmp(&b.gpu),
            _ => a.cpu.total_cmp(&b.cpu),
        };
        let ord = if dir == SortDir::Desc { ord.reverse() } else { ord };
        ord.then_with(|| a.key.cmp(&b.key))
    });
    out
}

pub(super) fn filter_and_sort_details<'a>(
    procs: &'a [ProcEntry],
    query: &str,
    col: SortCol,
    dir: SortDir,
) -> Vec<&'a ProcEntry> {
    let q = query.trim();
    let mut out: Vec<&'a ProcEntry> = procs
        .iter()
        .filter(|p| {
            if q.is_empty() {
                return true;
            }
            contains(&p.image, q)
                || contains(&p.display, q)
                || pid_matches(p.id.pid, q)
                || p.user.as_deref().is_some_and(|u| contains(u, q))
        })
        .collect();
    out.sort_by(|a, b| {
        let ord = match col {
            SortCol::Name => name_order(&a.image, &b.image),
            SortCol::Pid => a.id.pid.cmp(&b.id.pid),
            SortCol::Status => (a.status as u8).cmp(&(b.status as u8)),
            SortCol::User => name_order(a.user.as_deref().unwrap_or(""), b.user.as_deref().unwrap_or("")),
            SortCol::Cpu => a.cpu.total_cmp(&b.cpu),
            SortCol::Memory => a.mem.cmp(&b.mem),
            SortCol::Disk => a.disk_bps.cmp(&b.disk_bps),
            SortCol::Gpu => a.gpu.total_cmp(&b.gpu),
            SortCol::Threads => a.threads.cmp(&b.threads),
            SortCol::Handles => a.handles.cmp(&b.handles),
            SortCol::Priority => a.priority.map_or(99, |x| x as u8).cmp(&b.priority.map_or(99, |x| x as u8)),
            SortCol::Arch => a.arch.unwrap_or("").cmp(b.arch.unwrap_or("")),
        };
        let ord = if dir == SortDir::Desc { ord.reverse() } else { ord };
        ord.then(a.id.pid.cmp(&b.id.pid))
    });
    out
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::taskmgr::calc::{ProcId, build_process_groups};

    fn entry(pid: u32, image: &str, app: bool) -> ProcEntry {
        ProcEntry {
            id: ProcId { pid, create_time: 1 },
            image: image.into(),
            display: image.into(),
            exe_path: Some(format!(r"C:\Example\{image}")),
            has_window: app,
            ..Default::default()
        }
    }

    #[test]
    fn grouped_navigation_skips_headings_and_keeps_expanded_children_in_order() {
        let mut system = entry(7, "system", false);
        system.protected = true;
        let details = [system, entry(32, "agent", false), entry(15, "Tool", true), entry(12, "tool", true)];
        let groups = build_process_groups(details.to_vec());
        let app = groups.iter().find(|g| g.category == ProcessCategory::App).unwrap();
        let expanded = HashSet::from([app.key.clone()]);
        let mut view = ProcessView { query: "", grouped: true, filter: ProcessFilter::All, col: SortCol::Name, dir: SortDir::Asc, expanded: &expanded };
        let rows = view.rows(&groups, &[]);
        assert!(matches!(rows[0], ProcessRow::Section("Apps", 1)));
        assert!(matches!(rows[2], ProcessRow::Process { indented: true, .. }));
        assert!(matches!(rows[4], ProcessRow::Section("Background processes", 1)));
        assert!(matches!(rows[6], ProcessRow::Section("Windows processes", 1)));
        let keys: Vec<_> = rows.iter().filter_map(ProcessRow::key).collect();
        assert_eq!(keys, [app.key.as_str(), "pid:12", "pid:15", r"path:c:\example\agent", r"path:c:\example\system"]);

        view.query = "  15  ";
        let hits = view.rows(&groups, &[]);
        assert_eq!(hits.len(), 3);
        assert!(matches!(hits[0], ProcessRow::Group(_)));
        view.filter = ProcessFilter::Background;
        assert!(view.rows(&groups, &[]).is_empty());

        view.grouped = false;
        let flat = view.rows(&[], &details);
        assert!(matches!(flat.as_slice(), [ProcessRow::Process { indented: false, .. }]));
        assert_eq!(flat[0].key().as_deref(), Some("pid:15"));
    }

    #[test]
    fn ascii_matching_and_sorting_agree_with_lowercase_strings() {
        let names = ["", "tool", "TOOL", "Ab.cd", "A", "Z02", "uSer42", "Ä", "ä", "α-Z", "程序"];
        for a in names {
            for b in names {
                let (left, right) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
                assert_eq!(name_order(a,b),left.cmp(&right));
                assert_eq!(contains(a,b),left.contains(&right));
            }
        }
        assert!(pid_matches(10203, "020"));
        assert!(!pid_matches(10203, "1O2"));
    }

    #[test]
    fn sorting_user_names_keeps_the_pid_tie_breaker_in_both_directions() {
        let mut procs = vec![entry(12, "A", true), entry(9, "B", false), entry(1, "C", true)];
        procs[0].user = Some("Alice".into());
        procs[2].user = Some("ALICE".into());
        for dir in [SortDir::Asc, SortDir::Desc] {
            let rows = filter_and_sort_details(&procs, "  alI  ", SortCol::User, dir);
            assert_eq!(rows.iter().map(|p| p.id.pid).collect::<Vec<_>>(), [1, 12]);
        }
    }
}
