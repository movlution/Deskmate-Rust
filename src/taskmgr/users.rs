//! Logged-in user sessions (WTS) enumeration, aggregation, and Disconnect / Sign out.

use std::collections::HashMap;

use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_INFO_CLASS, WTS_SESSION_INFOW, WTSActive, WTSConnected, WTSDisconnectSession, WTSDisconnected, WTSDomainName,
    WTSEnumerateSessionsW, WTSFreeMemory, WTSLogoffSession, WTSQuerySessionInformationW, WTSUserName,
};
use windows::core::PWSTR;

use super::calc::{ProcEntry, ProcessGroup};
use super::endtask::ActionFeedback;
use crate::i18n::{tr, trf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum SessionState {
    Active,
    Disconnected,
    Other,
}

impl SessionState {
    pub fn label_key(self) -> &'static str {
        match self {
            SessionState::Active => k!("Active"),
            SessionState::Disconnected => k!("Disconnected"),
            SessionState::Other => k!("Other"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub session_id: u32,
    pub user: String,
    pub domain: String,
    pub state: SessionState,
}

#[derive(Clone, Debug)]
pub struct UserRow {
    pub session_id: u32,
    pub user: String,
    pub state: SessionState,
    pub cpu: f32,
    pub mem: u64,
    pub disk_bps: u64,
    pub gpu: f32,
    #[allow(dead_code)]
    pub proc_count: usize,
    pub groups: Vec<ProcessGroup>,
}

/// Lists active/disconnected user sessions via Windows Terminal Services.
pub fn list_sessions() -> Vec<SessionInfo> {
    let mut ptr: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    if unsafe { WTSEnumerateSessionsW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut ptr, &mut count) }.is_err() || ptr.is_null() {
        return Vec::new();
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, count as usize) };
    let mut out = Vec::new();
    for info in slice {
        let user = query_wts_string(info.SessionId, WTSUserName);
        if user.is_empty() {
            continue;
        }
        let domain = query_wts_string(info.SessionId, WTSDomainName);
        let state = if info.State == WTSActive || info.State == WTSConnected {
            SessionState::Active
        } else if info.State == WTSDisconnected {
            SessionState::Disconnected
        } else {
            SessionState::Other
        };
        out.push(SessionInfo { session_id: info.SessionId, user, domain, state });
    }
    unsafe { WTSFreeMemory(ptr.cast()) };
    out
}

fn query_wts_string(session_id: u32, class: WTS_INFO_CLASS) -> String {
    let mut buf = PWSTR::null();
    let mut bytes = 0u32;
    if unsafe { WTSQuerySessionInformationW(Some(WTS_CURRENT_SERVER_HANDLE), session_id, class, &mut buf, &mut bytes) }.is_err() || buf.is_null() {
        return String::new();
    }
    let s = unsafe { buf.to_string() }.unwrap_or_default();
    unsafe { WTSFreeMemory(buf.0.cast()) };
    s
}

/// Aggregates process resource usage under each logged-in user session.
pub fn aggregate_users(sessions: &[SessionInfo], groups: &[ProcessGroup], procs: &[ProcEntry]) -> Vec<UserRow> {
    let mut by_session: HashMap<u32, (f32, u64, u64, f32, usize)> = HashMap::new();
    for p in procs {
        let entry = by_session.entry(p.session_id).or_default();
        entry.0 = (entry.0 + p.cpu).min(100.0);
        entry.1 = entry.1.saturating_add(p.mem);
        entry.2 = entry.2.saturating_add(p.disk_bps);
        entry.3 = entry.3.max(p.gpu).min(100.0);
        entry.4 += 1;
    }
    sessions
        .iter()
        .map(|s| {
            let (cpu, mem, disk_bps, gpu, proc_count) = by_session.get(&s.session_id).copied().unwrap_or_default();
            let user_groups: Vec<ProcessGroup> = groups.iter().filter(|g| g.session_ids.contains(&s.session_id)).cloned().collect();
            let display = if s.domain.is_empty() { s.user.clone() } else { format!("{}\\{}", s.domain, s.user) };
            UserRow { session_id: s.session_id, user: display, state: s.state, cpu, mem, disk_bps, gpu, proc_count, groups: user_groups }
        })
        .collect()
}

/// Disconnects or logs off a user session.
pub fn control_session(session_id: u32, logoff: bool) -> ActionFeedback {
    let res = unsafe {
        if logoff {
            WTSLogoffSession(Some(WTS_CURRENT_SERVER_HANDLE), session_id, false)
        } else {
            WTSDisconnectSession(Some(WTS_CURRENT_SERVER_HANDLE), session_id, false)
        }
    };
    match res {
        Ok(()) => {
            let msg = if logoff { trf("Signed out session {}.", &[&session_id]) } else { trf("Disconnected session {}.", &[&session_id]) };
            ActionFeedback::Success(msg)
        }
        Err(_) => ActionFeedback::Error(tr("Windows refused that session action.").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taskmgr::calc::{ProcId, ProcessCategory, ProcessStatus};

    #[test]
    fn aggregate_users_sums_metrics_per_session() {
        let sessions = [
            SessionInfo { session_id: 1, user: "Alice".into(), domain: "PC".into(), state: SessionState::Active },
            SessionInfo { session_id: 2, user: "Bob".into(), domain: String::new(), state: SessionState::Disconnected },
        ];
        let p1 = ProcEntry { id: ProcId { pid: 10, create_time: 1 }, session_id: 1, cpu: 12.5, mem: 400, disk_bps: 100, gpu: 5.0, ..Default::default() };
        let p2 = ProcEntry { id: ProcId { pid: 11, create_time: 1 }, session_id: 1, cpu: 7.5, mem: 600, disk_bps: 50, gpu: 9.0, ..Default::default() };
        let g1 = ProcessGroup {
            key: "a".into(),
            display: "A".into(),
            exe_path: None,
            company: None,
            category: ProcessCategory::App,
            status: ProcessStatus::Running,
            cpu: 20.0,
            mem: 1000,
            disk_bps: 150,
            gpu: 9.0,
            session_ids: vec![1],
            children: vec![p1.clone(), p2.clone()],
            protected: false,
            admin: false,
        };
        let rows = aggregate_users(&sessions, &[g1], &[p1, p2]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].user, r"PC\Alice");
        assert_eq!((rows[0].cpu, rows[0].mem, rows[0].disk_bps, rows[0].gpu, rows[0].proc_count), (20.0, 1000, 150, 9.0, 2));
        assert_eq!(rows[0].groups.len(), 1);
        assert_eq!(rows[1].user, "Bob");
        assert_eq!(rows[1].proc_count, 0);
    }
}
