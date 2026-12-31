//! Windows Services (SCM) enumeration and Start / Stop / Restart control,
//! returning explicit elevation requests when access is denied.

use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SERVICE_NOT_ACTIVE};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, ENUM_SERVICE_STATUS_PROCESSW, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
    QueryServiceConfigW, QueryServiceStatus, SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_ENUMERATE_SERVICE, SERVICE_AUTO_START, SERVICE_CONTROL_STOP,
    SERVICE_DISABLED, SERVICE_PAUSED, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATE_ALL,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STOP, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_WIN32, StartServiceW,
};
use windows::core::{HSTRING, PCWSTR};

use super::endtask::ActionFeedback;
use crate::i18n::{tr, trf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ServiceStatus {
    Running,
    Stopped,
    Paused,
    StartPending,
    StopPending,
    Other,
}

impl ServiceStatus {
    pub fn label_key(self) -> &'static str {
        match self {
            ServiceStatus::Running => k!("Running"),
            ServiceStatus::Stopped => k!("Stopped"),
            ServiceStatus::Paused => k!("Paused"),
            ServiceStatus::StartPending => k!("Starting"),
            ServiceStatus::StopPending => k!("Stopping"),
            ServiceStatus::Other => k!("Unknown"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ServiceStartType {
    Automatic,
    Manual,
    Disabled,
    Unknown,
}

impl ServiceStartType {
    pub fn label_key(self) -> &'static str {
        match self {
            ServiceStartType::Automatic => k!("Automatic"),
            ServiceStartType::Manual => k!("Manual"),
            ServiceStartType::Disabled => k!("Disabled"),
            ServiceStartType::Unknown => k!("Unknown"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServiceItem {
    pub name: String,
    pub display_name: String,
    pub pid: u32,
    pub status: ServiceStatus,
    pub start_type: ServiceStartType,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ServiceOp {
    Start,
    Stop,
    Restart,
}

/// Validates a Windows service name before passing it to SCM, `sc.exe`, or `cmd.exe`.
/// Allows real Windows key names containing spaces or parentheses (such as
/// `Intel(R) TPM Provisioning Service`) while rejecting shell/quoting metacharacters
/// including `%`, `^`, and `!` that `cmd.exe` interprets even inside double quotes.
pub fn valid_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 256
        && name.trim() == name
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(c, '"' | '\'' | '&' | '|' | ';' | '<' | '>' | '`' | '\\' | '/' | '%' | '^' | '!')
        })
}

struct ScHandle(SC_HANDLE);
impl Drop for ScHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

/// Lists all Win32 services on the local machine. Call off the UI thread.
pub fn list_services() -> Vec<ServiceItem> {
    let Ok(raw_scm) = (unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) }) else {
        return Vec::new();
    };
    let scm = ScHandle(raw_scm);
    let mut needed = 0u32;
    let mut count = 0u32;
    let mut resume = 0u32;
    let _ = unsafe { EnumServicesStatusExW(scm.0, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_STATE_ALL, None, &mut needed, &mut count, Some(&mut resume), PCWSTR::null()) };
    if needed == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; needed as usize + 4096];
    let ok = unsafe {
        EnumServicesStatusExW(
            scm.0,
            SC_ENUM_PROCESS_INFO,
            SERVICE_WIN32,
            SERVICE_STATE_ALL,
            Some(&mut buf),
            &mut needed,
            &mut count,
            Some(&mut resume),
            PCWSTR::null(),
        )
    };
    if ok.is_err() {
        return Vec::new();
    }
    let entries = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize) };
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let name = unsafe { e.lpServiceName.to_string() }.unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let display_name = unsafe { e.lpDisplayName.to_string() }.unwrap_or_else(|_| name.clone());
        let status = match e.ServiceStatusProcess.dwCurrentState {
            SERVICE_RUNNING => ServiceStatus::Running,
            SERVICE_STOPPED => ServiceStatus::Stopped,
            SERVICE_PAUSED => ServiceStatus::Paused,
            SERVICE_START_PENDING => ServiceStatus::StartPending,
            SERVICE_STOP_PENDING => ServiceStatus::StopPending,
            _ => ServiceStatus::Other,
        };
        let start_type = query_start_type(scm.0, &name);
        out.push(ServiceItem {
            name,
            display_name,
            pid: e.ServiceStatusProcess.dwProcessId,
            status,
            start_type,
        });
    }
    out.sort_by(|a, b| super::rows::name_order(&a.name, &b.name));
    out
}

fn query_start_type(scm: SC_HANDLE, name: &str) -> ServiceStartType {
    let Ok(raw_svc) = (unsafe { OpenServiceW(scm, &HSTRING::from(name), SERVICE_QUERY_CONFIG) }) else {
        return ServiceStartType::Unknown;
    };
    let svc = ScHandle(raw_svc);
    let mut needed = 0u32;
    let _ = unsafe { QueryServiceConfigW(svc.0, None, 0, &mut needed) };
    if needed == 0 || needed > 32 * 1024 {
        return ServiceStartType::Unknown;
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    let ptr = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
    if unsafe { QueryServiceConfigW(svc.0, Some(ptr), needed, &mut needed) }.is_err() {
        return ServiceStartType::Unknown;
    }
    let cfg = unsafe { &*ptr };
    match cfg.dwStartType {
        SERVICE_AUTO_START => ServiceStartType::Automatic,
        SERVICE_DISABLED => ServiceStartType::Disabled,
        windows::Win32::System::Services::SERVICE_DEMAND_START => ServiceStartType::Manual,
        _ => ServiceStartType::Unknown,
    }
}

fn elevation_command_with(name: &str, op: ServiceOp, sc_exe: &str, ping_exe: &str) -> Option<(&'static str, String)> {
    if !valid_service_name(name) {
        return None;
    }
    let quoted_name = crate::platform::process::quote_windows_arg(name);
    Some(match op {
        ServiceOp::Start => ("sc.exe", format!("start {quoted_name}")),
        ServiceOp::Stop => ("sc.exe", format!("stop {quoted_name}")),
        // `/d` disables AutoRun registry hooks; `/s` strips only the outer quotes.
        // `ping -n 2` waits ~1 s reliably even with no interactive console stdin.
        ServiceOp::Restart => (
            "cmd.exe",
            format!("/d /s /c \"\"{sc_exe}\" stop \"{name}\" >nul & \"{ping_exe}\" -n 2 127.0.0.1 >nul & \"{sc_exe}\" start \"{name}\" >nul\""),
        ),
    })
}

fn elevation_command(name: &str, op: ServiceOp) -> Option<(&'static str, String)> {
    match op {
        ServiceOp::Start | ServiceOp::Stop => elevation_command_with(name, op, "sc.exe", "ping.exe"),
        ServiceOp::Restart => {
            let sc = crate::platform::process::system32("sc.exe")?;
            let ping = crate::platform::process::system32("ping.exe")?;
            elevation_command_with(name, op, &sc, &ping)
        }
    }
}

/// Starts, stops, or restarts a Windows service. Falls back to `NeedsElevation`
/// (pointing at System32 `sc.exe` / `cmd.exe /d /s /c` stop+start) if SCM rejects access.
pub fn control_service(name: &str, op: ServiceOp) -> ActionFeedback {
    let Some((tool, sc_args)) = elevation_command(name, op) else {
        return ActionFeedback::Error(tr("Invalid service name.").into());
    };
    let access = match op {
        ServiceOp::Start => SERVICE_START,
        ServiceOp::Stop => SERVICE_STOP,
        ServiceOp::Restart => SERVICE_START | SERVICE_STOP | SERVICE_QUERY_STATUS,
    };
    let scm = match unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) } {
        Ok(h) => ScHandle(h),
        Err(_) => {
            return ActionFeedback::NeedsElevation {
                message: trf("Administrator permission is required to change {}.", &[&name]),
                tool: tool.into(),
                args: sc_args,
            };
        }
    };
    let svc = match unsafe { OpenServiceW(scm.0, &HSTRING::from(name), access) } {
        Ok(h) => ScHandle(h),
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
            return ActionFeedback::NeedsElevation {
                message: trf("Administrator permission is required to change {}.", &[&name]),
                tool: tool.into(),
                args: sc_args,
            };
        }
        Err(_) => return ActionFeedback::Error(trf("Couldn't open service {}.", &[&name])),
    };

    let stop_svc = |h: SC_HANDLE| -> Result<(), windows::core::Error> {
        let mut st = SERVICE_STATUS::default();
        unsafe { ControlService(h, SERVICE_CONTROL_STOP, &mut st) }
    };
    let res = match op {
        ServiceOp::Start => unsafe { StartServiceW(svc.0, None) },
        ServiceOp::Stop => stop_svc(svc.0),
        ServiceOp::Restart => {
            match stop_svc(svc.0) {
                Ok(()) => {}
                Err(e) if e.code() == ERROR_SERVICE_NOT_ACTIVE.to_hresult() => {}
                Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                    return ActionFeedback::NeedsElevation {
                        message: trf("Administrator permission is required to change {}.", &[&name]),
                        tool: tool.into(),
                        args: sc_args,
                    };
                }
                Err(_) => return ActionFeedback::Error(trf("Windows couldn't complete that action for {}.", &[&name])),
            }
            if !wait_for_service_stopped(svc.0, 10_000) {
                return ActionFeedback::Error(trf("Windows couldn't complete that action for {}.", &[&name]));
            }
            unsafe { StartServiceW(svc.0, None) }
        }
    };
    match res {
        Ok(()) => ActionFeedback::Success(match op {
            ServiceOp::Start => trf("Started service {}", &[&name]),
            ServiceOp::Stop => trf("Stopped service {}", &[&name]),
            ServiceOp::Restart => trf("Restarted service {}", &[&name]),
        }),
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => ActionFeedback::NeedsElevation {
            message: trf("Administrator permission is required to change {}.", &[&name]),
            tool: tool.into(),
            args: sc_args,
        },
        Err(_) => ActionFeedback::Error(trf("Windows couldn't complete that action for {}.", &[&name])),
    }
}

fn should_continue_stop_wait(state: SERVICE_STATUS_CURRENT_STATE, elapsed_ms: u64, timeout_ms: u64) -> bool {
    state != SERVICE_STOPPED && elapsed_ms < timeout_ms
}

fn wait_for_service_stopped(svc: SC_HANDLE, timeout_ms: u64) -> bool {
    let start = std::time::Instant::now();
    loop {
        let mut st = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(svc, &mut st) }.is_err() {
            return false;
        }
        if st.dwCurrentState == SERVICE_STOPPED {
            return true;
        }
        let elapsed = start.elapsed().as_millis() as u64;
        if !should_continue_stop_wait(st.dwCurrentState, elapsed, timeout_ms) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_name_validator_rejects_shell_metacharacters() {
        assert!(valid_service_name("Spooler"));
        assert!(valid_service_name("wuauserv"));
        assert!(valid_service_name("CDPUserSvc_1a2b3c"));
        assert!(valid_service_name("Intel(R) TPM Provisioning Service"));
        assert!(!valid_service_name(""));
        assert!(!valid_service_name(" Spooler"));
        assert!(!valid_service_name("Spooler "));
        assert!(!valid_service_name("svc & calc"));
        assert!(!valid_service_name("svc\"name"));
        assert!(!valid_service_name("bad/name"));
        assert!(!valid_service_name("svc%PATH%"));
        assert!(!valid_service_name("svc^calc"));
        assert!(!valid_service_name("svc!VAR!"));
        assert!(!valid_service_name("svc\ncalc"));
    }

    #[test]
    fn elevated_commands_disable_autorun_quote_safely_and_use_system32_paths() {
        let sc = r"C:\Windows\System32\sc.exe";
        let ping = r"C:\Windows\System32\ping.exe";
        assert_eq!(elevation_command_with("Spooler", ServiceOp::Start, sc, ping), Some(("sc.exe", "start Spooler".into())));
        assert_eq!(elevation_command_with("Spooler", ServiceOp::Stop, sc, ping), Some(("sc.exe", "stop Spooler".into())));
        assert_eq!(
            elevation_command_with("Intel(R) TPM Provisioning Service", ServiceOp::Start, sc, ping),
            Some(("sc.exe", r#"start "Intel(R) TPM Provisioning Service""#.into()))
        );
        let (tool, args) = elevation_command_with("Intel(R) TPM Provisioning Service", ServiceOp::Restart, sc, ping).unwrap();
        assert_eq!(tool, "cmd.exe");
        assert!(args.starts_with("/d /s /c \""));
        assert!(args.ends_with('"'));
        assert!(args.contains(&format!(r#""{sc}" stop "Intel(R) TPM Provisioning Service" >nul"#)));
        assert!(args.contains(&format!(r#""{ping}" -n 2 127.0.0.1 >nul"#)));
        assert!(args.contains(&format!(r#""{sc}" start "Intel(R) TPM Provisioning Service" >nul"#)));
        assert!(!args.contains("timeout"));
        assert_eq!(elevation_command_with("svc%COMSPEC%", ServiceOp::Restart, sc, ping), None);
        assert_eq!(elevation_command_with("svc^calc", ServiceOp::Restart, sc, ping), None);
        assert_eq!(elevation_command_with("svc!x!", ServiceOp::Restart, sc, ping), None);
    }

    #[test]
    fn stop_wait_stops_on_stopped_state_or_timeout() {
        assert!(!should_continue_stop_wait(SERVICE_STOPPED, 0, 10_000));
        assert!(should_continue_stop_wait(SERVICE_STOP_PENDING, 0, 10_000));
        assert!(should_continue_stop_wait(SERVICE_RUNNING, 9_999, 10_000));
        assert!(!should_continue_stop_wait(SERVICE_STOP_PENDING, 10_000, 10_000));
    }
}
