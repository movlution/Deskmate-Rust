//! Adapted from PixelPerch #36 and 7501405 (MIT). The fork adds target epochs and keeps device cache in memory only.
//! Screen brightness: the built-in panel through WMI, external monitors
//! through DDC/CI. Both are best-effort; a PC with neither gets Unsupported.

use std::sync::Mutex;

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR, GetPhysicalMonitorsFromHMONITOR,
    PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, CoSetProxyBlanket, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
    WbemLocator,
};
use windows::core::{BOOL, BSTR, PCWSTR, Result, w};

/// A screen whose brightness can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The laptop's own panel, through WMI.
    BuiltIn,
    /// An external monitor that answers DDC/CI: the 1st, 2nd, ... one.
    External(usize),
}

/// The screens in the order the brightness card goes through them: the
/// built-in panel first.
pub fn screens(built_in: bool, externals: usize) -> Vec<Screen> {
    built_in.then_some(Screen::BuiltIn).into_iter().chain((0..externals).map(Screen::External)).collect()
}

/// The next screen after `now` (the first when `now` is gone).
pub fn next_screen(all: &[Screen], now: Option<Screen>) -> Option<Screen> {
    let at = now.and_then(|n| all.iter().position(|s| *s == n));
    match at {
        Some(i) => all.get((i + 1) % all.len()).copied(),
        None => all.first().copied(),
    }
}

/// One open control surface's exact monitor snapshot. After a hotplug or
/// cycle, old click/scroll/drag messages cannot retarget a different device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenView {
    pub epoch: u64,
    pub chosen: Option<Screen>,
    pub count: usize,
}
impl ScreenView {
    pub fn accepts(self, epoch: u64) -> bool { self.chosen.is_some() && epoch != 0 && self.epoch == epoch }
    pub fn label(self) -> Option<String> {
        if self.count < 2 { return None; }
        match self.chosen? {
            Screen::BuiltIn => Some(crate::i18n::tr("Built-in screen").into()),
            Screen::External(i) => Some(crate::i18n::trf("Screen {}", &[&(i + 1)])),
        }
    }
    pub fn is_external(self) -> bool { matches!(self.chosen, Some(Screen::External(_))) }
}

pub struct Display {
    wmi: Option<IWbemServices>,
    epoch: u64,
    built_in: bool,
    /// External monitors that answered DDC/CI when last looked for.
    ddc: Vec<Ddc>,
    /// The screen the slider changes; only that one (#36).
    chosen: Option<Screen>,
    /// The monitors there were when last looked for (handles and device IDs).
    monitors: Vec<MonitorKey>,
    /// When the chosen screen last failed to answer and was looked for again.
    looked: Option<std::time::Instant>,
}

impl Display {
    pub fn new() -> Display {
        let wmi = connect().ok();
        let mut d = Display { wmi, epoch: 0, built_in: false, ddc: Vec::new(), chosen: None, monitors: Vec::new(), looked: None };
        d.find_screens();
        d
    }

    /// Looks again for the screens whose brightness can change. It talks to
    /// each external monitor, which is slow: only at the start, when a
    /// monitor comes or goes, and when the user switches screens.
    fn find_screens(&mut self) {
        self.epoch = self.epoch.wrapping_add(1).max(1);
        self.built_in = self.wmi.as_ref().is_some_and(|s| wmi_brightness(s).is_ok());
        let list = connected_monitors();
        let old = match self.chosen {
            Some(Screen::External(i)) => self.ddc.get(i).and_then(|d| d.identity.clone()),
            _ => None,
        };
        self.ddc = ddc_screens(&list);
        self.monitors = list.into_iter().map(|(_, k)| k).collect();
        let identities: Vec<_> = self.ddc.iter().map(|d| d.identity.as_ref()).collect();
        self.chosen = reselect(self.built_in, old.as_ref(), &identities);
    }

    /// A monitor was plugged in, out or swapped: look again.
    pub fn follow_monitors(&mut self) {
        let now: Vec<MonitorKey> = connected_monitors().into_iter().map(|(_, k)| k).collect();
        if now != self.monitors {
            self.find_screens();
        }
    }

    /// The chosen screen didn't answer (its handle can go stale over sleep):
    /// looks for the screens again, at most every half minute, and reads
    /// the brightness again.
    pub fn look_again(&mut self) -> Option<f32> {
        let now = std::time::Instant::now();
        if !should_look_again(self.chosen, self.looked, now) {
            return None;
        }
        self.looked = Some(now);
        self.find_screens();
        self.brightness()
    }

    pub(crate) fn view(&self) -> ScreenView {
        ScreenView { epoch: self.epoch, chosen: self.chosen(), count: self.built_in as usize + self.ddc.len() }
    }

    pub fn screens(&self) -> Vec<Screen> {
        screens(self.built_in, self.ddc.len())
    }

    pub fn chosen(&self) -> Option<Screen> {
        self.chosen
    }

    /// The slider goes on to the next screen.
    pub fn switch_screen(&mut self) {
        self.find_screens();
        self.chosen = next_screen(&self.screens(), self.chosen);
    }

    /// The chosen screen's brightness, 0..=1.
    pub fn brightness(&self) -> Option<f32> {
        match self.chosen? {
            Screen::BuiltIn => self.wmi.as_ref().and_then(|s| wmi_brightness(s).ok()).map(|v| f32::from(v) / 100.0),
            Screen::External(i) => self.ddc.get(i)?.get(),
        }
    }

    /// Changes the chosen screen only.
    pub fn set_brightness(&self, v: f32) -> bool {
        let pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
        match self.chosen {
            Some(Screen::BuiltIn) => self.wmi.as_ref().is_some_and(|s| wmi_set(s, pct).is_ok()),
            Some(Screen::External(i)) => self.ddc.get(i).is_some_and(|m| m.set(v)),
            None => false,
        }
    }
}

fn connect() -> Result<IWbemServices> {
    unsafe {
        let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
        let svc = loc.ConnectServer(&BSTR::from(r"root\wmi"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)?;
        CoSetProxyBlanket(&svc, RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE, None, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE, None, EOAC_NONE)?;
        Ok(svc)
    }
}

fn first(svc: &IWbemServices, query: &str) -> Result<IWbemClassObject> {
    unsafe {
        let it = svc.ExecQuery(&BSTR::from("WQL"), &BSTR::from(query), WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None)?;
        let mut row = [None];
        let mut got = 0u32;
        it.Next(WBEM_INFINITE, &mut row, &mut got).ok()?;
        row[0].take().ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))
    }
}

fn wmi_brightness(svc: &IWbemServices) -> Result<u8> {
    let obj = first(svc, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE")?;
    let mut v = VARIANT::default();
    unsafe { obj.Get(w!("CurrentBrightness"), 0, &mut v, None, None)? };
    u32::try_from(&v).map(|x| x.min(100) as u8)
}

/// A VT_I4 variant (WMI coerces it to the property's integer type).
fn int_variant(v: i32) -> VARIANT {
    let inner = VARIANT_0_0 { vt: VT_I4, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { lVal: v } };
    VARIANT { Anonymous: VARIANT_0 { Anonymous: std::mem::ManuallyDrop::new(inner) } }
}

fn wmi_set(svc: &IWbemServices, pct: u8) -> Result<()> {
    unsafe {
        let inst = first(svc, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active=TRUE")?;
        let mut path = VARIANT::default();
        inst.Get(w!("__PATH"), 0, &mut path, None, None)?;
        let path = BSTR::try_from(&path)?;
        let mut class = None;
        svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), Default::default(), None, Some(&mut class), None)?;
        let class = class.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        let mut def = None;
        class.GetMethod(w!("WmiSetBrightness"), 0, &mut def, std::ptr::null_mut())?;
        let def = def.ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        let args = def.SpawnInstance(0)?;
        args.Put(w!("Timeout"), 0, &int_variant(0), 0)?;
        args.Put(w!("Brightness"), 0, &int_variant(i32::from(pct)), 0)?;
        svc.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), Default::default(), None, &args, None, None)
    }
}

/// One external monitor that speaks DDC/CI, with the range it reported.
struct Ddc {
    identity: Option<MonitorKey>,
    monitor: PHYSICAL_MONITOR,
    min: u32,
    max: u32,
}

impl Ddc {
    fn get(&self) -> Option<f32> {
        let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
        let ok = unsafe { GetMonitorBrightness(self.monitor.hPhysicalMonitor, &mut min, &mut cur, &mut max) } != 0;
        (ok && max > min).then(|| (cur.clamp(min, max) - min) as f32 / (max - min) as f32)
    }

    fn set(&self, v: f32) -> bool {
        let target = self.min + ((self.max - self.min) as f32 * v.clamp(0.0, 1.0)).round() as u32;
        unsafe { SetMonitorBrightness(self.monitor.hPhysicalMonitor, target) != 0 }
    }
}

impl Drop for Ddc {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyPhysicalMonitors(&[self.monitor]);
        }
    }
}

fn monitors() -> Vec<HMONITOR> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let list = unsafe { &mut *(out.0 as *mut Vec<HMONITOR>) };
        list.push(h);
        BOOL(1)
    }
    let mut mons: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut mons as *mut _ as isize));
    }
    mons
}

/// A connected monitor's identity: handle plus PnP device ID (read from GDI,
/// without touching DDC/CI) so a swapped monitor is still probed afresh even
/// if Windows reuses the handle.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MonitorKey {
    handle: isize,
    device: String,
}

// A reordered external list must not silently choose the new occupant of the
// old slot. If unavailable or ambiguous, reset to the first supported screen;
// find_screens has already advanced the published input epoch.
fn reselect(built_in: bool, old: Option<&MonitorKey>, current: &[Option<&MonitorKey>]) -> Option<Screen> {
    if let Some(key) = old {
        let mut matches = current.iter().enumerate().filter(|(_, item)| **item == Some(key));
        if let Some((i, _)) = matches.next() {
            if matches.next().is_none() { return Some(Screen::External(i)); }
        }
    }
    if built_in { Some(Screen::BuiltIn) } else { (!current.is_empty()).then_some(Screen::External(0)) }
}

fn monitor_device_id(h: HMONITOR) -> String {
    unsafe {
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(h, &mut mi as *mut _ as *mut _).as_bool() {
            return String::new();
        }
        let mut dev = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        if !EnumDisplayDevicesW(PCWSTR(mi.szDevice.as_ptr()), 0, &mut dev, 0).as_bool() {
            return String::new();
        }
        let len = dev.DeviceID.iter().position(|&c| c == 0).unwrap_or(dev.DeviceID.len());
        String::from_utf16_lossy(&dev.DeviceID[..len])
    }
}

fn connected_monitors() -> Vec<(HMONITOR, MonitorKey)> {
    monitors().into_iter().map(|h| (h, MonitorKey { handle: h.0 as isize, device: monitor_device_id(h) })).collect()
}

/// The least time between two looks for a screen that stopped answering.
const LOOK_AGAIN_SECS: u64 = 30;

/// Only re-probe when a previously working screen stopped answering (e.g.
/// stale handle after sleep), not when no screen supported brightness at all.
fn should_look_again(chosen: Option<Screen>, looked: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    chosen.is_some() && looked.is_none_or(|t| now.saturating_duration_since(t) >= std::time::Duration::from_secs(LOOK_AGAIN_SECS))
}

/// Remembers which monitors answered DDC/CI and which failed, across
/// `Display` instances (Quick Controls drops its service on close). A monitor
/// that never supported DDC/CI is skipped while it stays connected: active
/// adapters such as DP-to-VGA blank the screen on every failed
/// `GetMonitorBrightness` query (#85).
struct DdcMemory<K> {
    worked: Vec<K>,
    failed: Vec<K>,
}

impl<K> DdcMemory<K> {
    const fn new() -> DdcMemory<K> {
        DdcMemory { worked: Vec::new(), failed: Vec::new() }
    }
}

impl<K: Clone + PartialEq> DdcMemory<K> {
    fn probe<T>(&mut self, current: &[K], mut query: impl FnMut(&K) -> Vec<T>) -> Vec<T> {
        self.worked.retain(|k| current.contains(k));
        self.failed.retain(|k| current.contains(k));
        let mut out = Vec::new();
        for key in current {
            if self.failed.contains(key) {
                continue;
            }
            let found = query(key);
            if found.is_empty() {
                if !self.worked.contains(key) {
                    self.failed.push(key.clone());
                }
            } else {
                if !self.worked.contains(key) {
                    self.worked.push(key.clone());
                }
                out.extend(found);
            }
        }
        out
    }
}

static DDC_MEMORY: Mutex<DdcMemory<MonitorKey>> = Mutex::new(DdcMemory::new());

fn probe_ddc_monitor(h: HMONITOR, key: &MonitorKey) -> Vec<Ddc> {
    let mut n = 0u32;
    if unsafe { GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n) }.is_err() || n == 0 {
        return Vec::new();
    }
    let mut list = vec![PHYSICAL_MONITOR::default(); n as usize];
    if unsafe { GetPhysicalMonitorsFromHMONITOR(h, &mut list) }.is_err() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for monitor in list {
        let (mut min, mut cur, mut max) = (0u32, 0u32, 0u32);
        if unsafe { GetMonitorBrightness(monitor.hPhysicalMonitor, &mut min, &mut cur, &mut max) } != 0 && max > min {
            // A logical monitor with several physical panels does not uniquely
            // identify one panel. Never restore its selection by the old ordinal.
            let identity = (n == 1 && !key.device.is_empty()).then(|| key.clone());
            out.push(Ddc { identity, monitor, min, max });
        } else {
            unsafe {
                let _ = DestroyPhysicalMonitors(&[monitor]);
            }
        }
    }
    out
}

/// Every external monitor that answers a brightness question; the rest
/// (the built-in panel and monitors without DDC/CI) are let go at once and
/// remembered so they are not queried again until unplugged or replaced.
fn ddc_screens(connected: &[(HMONITOR, MonitorKey)]) -> Vec<Ddc> {
    let keys: Vec<MonitorKey> = connected.iter().map(|(_, k)| k.clone()).collect();
    let mut mem = DDC_MEMORY.lock().unwrap_or_else(|e| e.into_inner());
    mem.probe(&keys, |key| {
        connected.iter().find(|(_, k)| k == key).map(|(h, _)| probe_ddc_monitor(*h, key)).unwrap_or_default()
    })
}

#[cfg(test)]
mod screen_tests {
    use super::*;

    #[test]
    fn reordering_preserves_only_the_exact_physical_target_or_resets() {
        let a = MonitorKey { handle: 1, device: "A".into() };
        let b = MonitorKey { handle: 2, device: "B".into() };
        assert_eq!(reselect(true, Some(&b), &[Some(&b), Some(&a)]), Some(Screen::External(0)));
        assert_eq!(reselect(true, Some(&a), &[Some(&b), Some(&a)]), Some(Screen::External(1)));
        assert_eq!(reselect(true, Some(&a), &[Some(&b)]), Some(Screen::BuiltIn));
        assert_eq!(reselect(true, Some(&a), &[Some(&a), Some(&a)]), Some(Screen::BuiltIn));
        assert_eq!(reselect(false, Some(&a), &[]), None);
    }

    #[test]
    fn only_the_current_addressable_screen_accepts_an_input_epoch() {
        let live = ScreenView { epoch: 12, chosen: Some(Screen::BuiltIn), count: 1 };
        assert!(live.accepts(12));
        assert!(!live.accepts(0));
        assert!(!live.accepts(11));
        assert!(live.label().is_none(), "a single monitor retains the ordinary brightness label");
        assert!(!ScreenView { chosen: None, ..live }.accepts(12));
        assert!(!live.is_external());
        assert!(ScreenView { chosen: Some(Screen::External(0)), ..live }.is_external());
    }

    #[test]
    fn brightness_goes_through_the_screens_built_in_first() {
        let all = screens(true, 2);
        assert_eq!(all, [Screen::BuiltIn, Screen::External(0), Screen::External(1)]);
        assert_eq!(next_screen(&all, Some(Screen::BuiltIn)), Some(Screen::External(0)));
        assert_eq!(next_screen(&all, Some(Screen::External(1))), Some(Screen::BuiltIn), "round again");
        // A monitor that went away: back to the first.
        assert_eq!(next_screen(&screens(true, 0), Some(Screen::External(1))), Some(Screen::BuiltIn));
        assert_eq!(next_screen(&[], None), None);
        assert_eq!(screens(false, 1), [Screen::External(0)]);
    }

    #[test]
    fn a_monitor_that_fails_ddc_is_skipped_until_disconnected() {
        let mut mem = DdcMemory::new();
        let (hdmi, vga) = (1, 2);
        let mut queried = Vec::new();
        let found = mem.probe(&[hdmi, vga], |&m| {
            queried.push(m);
            if m == hdmi { vec!["hdmi"] } else { vec![] }
        });
        assert_eq!(found, ["hdmi"]);
        assert_eq!(queried, [hdmi, vga]);

        // Reopening Quick Controls does not query the failing monitor again.
        queried.clear();
        let found = mem.probe(&[hdmi, vga], |&m| {
            queried.push(m);
            if m == hdmi { vec!["hdmi"] } else { vec![] }
        });
        assert_eq!(found, ["hdmi"]);
        assert_eq!(queried, [hdmi]);

        // Once disconnected, a later monitor on that slot is probed again.
        queried.clear();
        let _ = mem.probe(&[hdmi], |&m| {
            queried.push(m);
            vec!["hdmi"]
        });
        queried.clear();
        let found = mem.probe(&[hdmi, vga], |&m| {
            queried.push(m);
            vec![m]
        });
        assert_eq!(found, [hdmi, vga]);
        assert_eq!(queried, [hdmi, vga]);
    }

    #[test]
    fn a_swapped_monitor_with_the_same_handle_is_probed_again() {
        let mut mem = DdcMemory::new();
        let old = MonitorKey { handle: 2, device: "MONITOR\\OLD".into() };
        let new = MonitorKey { handle: 2, device: "MONITOR\\NEW".into() };
        assert!(mem.probe(std::slice::from_ref(&old), |_| Vec::<&str>::new()).is_empty());
        let mut probed = false;
        let found = mem.probe(std::slice::from_ref(&new), |_| {
            probed = true;
            vec!["ddc"]
        });
        assert!(probed);
        assert_eq!(found, ["ddc"]);
    }

    #[test]
    fn a_previously_working_monitor_is_not_permanently_skipped_after_a_miss() {
        let mut mem = DdcMemory::new();
        assert_eq!(mem.probe(&[1], |_| vec!["ok"]), ["ok"]);
        // A transient miss (for instance waking from sleep) still retries next time.
        assert!(mem.probe(&[1], |_| Vec::<&str>::new()).is_empty());
        let mut retried = false;
        let found = mem.probe(&[1], |_| {
            retried = true;
            vec!["back"]
        });
        assert!(retried);
        assert_eq!(found, ["back"]);
    }

    #[test]
    fn look_again_waits_for_a_chosen_screen_and_its_cooldown() {
        let now = std::time::Instant::now();
        let old = now - std::time::Duration::from_secs(LOOK_AGAIN_SECS);
        let recent = now - std::time::Duration::from_secs(LOOK_AGAIN_SECS - 1);
        assert!(!should_look_again(None, None, now));
        assert!(!should_look_again(None, Some(old), now));
        assert!(should_look_again(Some(Screen::External(0)), None, now));
        assert!(!should_look_again(Some(Screen::External(0)), Some(recent), now));
        assert!(should_look_again(Some(Screen::External(0)), Some(old), now));
    }
}
