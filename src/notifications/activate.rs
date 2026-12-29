//! Dispatches the original body activation of a clicked notification.
//! The listener exposes visual content, not activation arguments. The
//! existing Windows toast store is queried read-only for the selected,
//! revalidated notification, never scraped or retained. An unsupported or
//! ambiguous route reports that a direct target is unavailable; never opens the Windows panel.

use std::ffi::{CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Foundation::{Uri, AsyncStatus};
use windows::System::{LaunchQuerySupportStatus, LaunchQuerySupportType, Launcher, LauncherOptions};
use windows::UI::Notifications::NotificationKinds;
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use crate::events::{AppEvent, EventSender};
use super::store::NotifItem;

use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, PROPERTYKEY};
use windows::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoAllowSetForegroundWindow, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IPersistFile, STGM_READ, CoEnableCallCancellation, CoDisableCallCancellation, CoCancelCall, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Variant::VT_CLSID;
use windows::Win32::UI::Notifications::INotificationActivationCallback;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT,
    SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL};
use windows::core::{GUID, HSTRING, Interface, PCSTR, PCWSTR, PWSTR, w};

use crate::log;
use crate::platform::{shell as os_shell, win_facts};

const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
const PKEY_TOAST_ACTIVATOR_CLSID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 26 };
const START_MENU_DEPTH: usize = 4;

/// How a Windows toast asks to be opened when clicked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToastActivation {
    /// `<toast activationType="protocol" launch="<uri>">`.
    Protocol(String),
    /// The toast explicitly targets a particular registered package.
    TargetedProtocol { uri: String, package: String },
    /// `<toast launch="<args>">` (default `activationType="foreground"`).
    Foreground(Option<String>),
}

/// Parses the root `<toast ...>` attributes (`activationType` and `launch`)
/// from a Windows toast XML payload.
pub fn parse_toast_xml(xml: &str) -> Option<ToastActivation> {
    let tag = find_toast_start_tag(xml)?;
    let attrs = parse_tag_attrs(tag);
    let mut activation_type = None;
    let mut launch = None;
    let mut target_package = None;
    for (k, v) in attrs {
        if k.eq_ignore_ascii_case("activationType") {
            if activation_type.replace(v).is_some() { return None; }
        } else if k.eq_ignore_ascii_case("launch") {
            if launch.replace(v).is_some() { return None; }
        } else if k.eq_ignore_ascii_case("protocolActivationTargetApplicationPfn") {
            if target_package.replace(v).is_some() { return None; }
        }
    }
    let launch = launch.filter(|s| !s.is_empty() && !s.contains('\0'));
    match activation_type.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None | Some("foreground") => Some(ToastActivation::Foreground(launch)),
        Some("protocol") => {
            let uri = launch?;
            if !is_safe_protocol_uri(&uri) && system_navigation_package(&uri).is_none() { return None; }
            if let Some(package) = target_package {
                if package.is_empty() || !package.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) { return None; }
                Some(ToastActivation::TargetedProtocol { uri, package })
            } else { Some(ToastActivation::Protocol(uri)) }
        }
        // A body click is never a dismiss/reply/background action.
        _ => None,
    }
}

fn find_toast_start_tag(xml: &str) -> Option<&str> {
    let bytes = xml.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            let end = xml[i + 4..].find("-->").map(|p| i + 4 + p + 3)?;
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"<?") {
            let end = xml[i + 2..].find("?>").map(|p| i + 2 + p + 2)?;
            i = end;
            continue;
        }
        let rest = xml.get(i + 1..)?;
        if rest.get(..5).is_some_and(|prefix| prefix.eq_ignore_ascii_case("toast")) {
            let after = rest.as_bytes().get(5).copied();
            if after.is_some_and(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/') {
                let end = find_tag_end(&xml[i + 6..])?;
                return Some(&xml[i + 6..i + 6 + end]);
            }
        }
        // No nested/fake toast root inside an unrelated XML element.
        return None;
    }
    None
}

fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (idx, b) in s.bytes().enumerate() {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

/// Finds `ToastActivatorCLSID` inside the `<Application Id="<app_id>">` block
/// of an `AppxManifest.xml`.
pub fn parse_manifest_toast_activator_clsid(xml: &str, app_id: &str) -> Option<GUID> {
    if app_id.is_empty() {
        return None;
    }
    let bytes = xml.as_bytes();
    let mut i = 0;
    let mut in_matching_app = false;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            let end = xml[i + 4..].find("-->").map(|p| i + 4 + p + 3)?;
            i = end;
            continue;
        }
        if bytes[i..].starts_with(b"<?") {
            let end = xml[i + 2..].find("?>").map(|p| i + 2 + p + 2)?;
            i = end;
            continue;
        }
        let rest = xml.get(i + 1..)?;
        let end = find_tag_end(rest)?;
        let raw_tag = &rest[..end];
        let trimmed = raw_tag.trim_start();
        if let Some(close_name) = trimmed.strip_prefix('/') {
            let name = close_name.split_whitespace().next().unwrap_or("");
            if xml_local_name(name).eq_ignore_ascii_case("Application") {
                in_matching_app = false;
            }
            i += 1 + end + 1;
            continue;
        }
        let name_end = trimmed.find(|c: char| c.is_ascii_whitespace() || c == '/').unwrap_or(trimmed.len());
        let name = &trimmed[..name_end];
        let local = xml_local_name(name);
        let attr_str = trimmed[name_end..].trim_end();
        let self_closing = attr_str.ends_with('/');
        let attr_str = attr_str.strip_suffix('/').unwrap_or(attr_str);

        if local.eq_ignore_ascii_case("Application") {
            let matches_id = parse_tag_attrs(attr_str).into_iter().any(|(k, v)| k.eq_ignore_ascii_case("Id") && v.eq_ignore_ascii_case(app_id));
            in_matching_app = matches_id && !self_closing;
        } else if in_matching_app
            && local.eq_ignore_ascii_case("ToastNotificationActivation")
            && let Some((_, clsid)) = parse_tag_attrs(attr_str).into_iter().find(|(k, _)| k.eq_ignore_ascii_case("ToastActivatorCLSID"))
            && let Some(g) = parse_guid(&clsid)
        {
            return Some(g);
        }
        i += 1 + end + 1;
    }
    None
}

fn xml_local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn parse_tag_attrs(tag: &str) -> Vec<(&str, String)> {
    let mut out = Vec::new();
    let bytes = tag.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let q = bytes[i];
        if q != b'"' && q != b'\'' {
            continue;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != q {
            i += 1;
        }
        if !name.is_empty() {
            out.push((name, unescape_xml(&tag[val_start..i])));
        }
        if i < bytes.len() {
            i += 1;
        }
    }
    out
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let ent = &after[..semi];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
                _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
                _ => None,
            };
            if let Some(c) = ch {
                out.push(c);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The listener projects classic toast templates into its ToastGeneric
/// binding. Match only the one original visual binding and its main text:
/// attribution identifies the source, not part of the title or body.
fn payload_matches(xml: &str, expected: &NotifItem) -> bool {
    let Some(lines) = payload_text_lines(xml) else { return false; };
    let same = |parts: &[String]| {
        let (title, body) = super::listener::split_text(parts);
        !title.is_empty() && title == expected.title && body == expected.body
    };
    // WinRT may expose attribution on some builds/providers. Accept only
    // one of two complete projections from this SAME binding: never choose
    // individual lines and never use attribution as the only evidence.
    lines.main.iter().any(|s| !s.trim().is_empty())
        && (same(&lines.main) || lines.full.as_deref().is_some_and(same))
}

fn main_toast_template(name: &str) -> bool {
    matches!(name, "ToastGeneric"
        | "ToastText01" | "ToastText02" | "ToastText03" | "ToastText04"
        | "ToastImageAndText01" | "ToastImageAndText02" | "ToastImageAndText03" | "ToastImageAndText04")
}

// Refuse malformed/duplicate attributes rather than projecting a partial
// tag. This is only a closed projection of a toast, not a general XML DOM.
fn visual_attrs(mut s: &str) -> Option<Vec<(&str, String)>> {
    let mut attrs = Vec::new();
    while !s.trim().is_empty() {
        if !s.starts_with(char::is_whitespace) { return None; }
        s = s.trim_start();
        let end = s.find(|c: char| c.is_whitespace() || c == '=')?;
        let name = &s[..end];
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b,b'-'|b'.'|b'_'|b':'))
            || attrs.iter().any(|(k,_)| *k == name) { return None; }
        s = s[end..].trim_start().strip_prefix('=')?.trim_start();
        let q = *s.as_bytes().first()?;
        if q != b'\'' && q != b'"' { return None; }
        let tail = &s[1..];
        let stop = tail.find(q as char)?;
        let value = &tail[..stop];
        if value.contains('<') { return None; }
        attrs.push((name, visual_value(value)?));
        s = &tail[stop+1..];
    }
    Some(attrs)
}

// Unlike the permissive legacy manifest reader, an unrecognized XML
// reference is not evidence about the original notification.
fn visual_value(value: &str) -> Option<String> {
    let mut rest = value;
    while let Some((_, tail)) = rest.split_once('&') {
        let (ent, next) = tail.split_once(';')?;
        if !matches!(ent, "amp" | "lt" | "gt" | "quot" | "apos") {
            let num = if let Some(hex) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
                u32::from_str_radix(hex,16).ok()?
            } else {
                let dec = ent.strip_prefix('#')?;
                if dec.is_empty() || !dec.bytes().all(|b| b.is_ascii_digit()) { return None; }
                dec.parse().ok()?
            };
            if !matches!(num, 9 | 10 | 13 | 0x20..=0xd7ff | 0xe000..=0xfffd | 0x10000..=0x10ffff) { return None; }
        }
        rest = next;
    }
    Some(unescape_xml(value))
}

#[derive(Default)]
struct PayloadLines {
    main: Vec<String>,
    full: Option<Vec<String>>, // allocated only for explicit attribution
}

impl PayloadLines {
    fn push(&mut self, value: String, main: bool) {
        if main {
            if let Some(all) = &mut self.full { all.push(value.clone()); }
            self.main.push(value);
        } else {
            self.full.get_or_insert_with(|| self.main.clone()).push(value);
        }
    }
}

fn payload_text_lines(xml: &str) -> Option<PayloadLines> {
    let mut rest = xml;
    let mut stack: Vec<&str> = Vec::new();
    let (mut saw_root, mut saw_visual, mut saw_binding, mut generic_binding) = (false, false, false, false);
    let mut text_node: Option<(bool, String)> = None; // (is_main, accumulated text)
    let mut lines = PayloadLines::default();
    while let Some((chars, tag)) = rest.split_once('<') {
        if let Some((_, buf)) = &mut text_node {
            if chars.contains("]]>") { return None; }
            // XML 1.0 normalizes literal line endings before resolving
            // entities. An explicit &#13; remains CR. Opaque launch
            // arguments never pass through this visual-text normalization.
            let value = if chars.contains('\r') {
                visual_value(&chars.replace("\r\n", "\n").replace('\r', "\n"))?
            } else { visual_value(chars)? };
            buf.push_str(&value);
            if let Some(cdata) = tag.strip_prefix("![CDATA[") {
                let (inside, next) = cdata.split_once("]]>")?;
                if inside.contains('\r') {
                    buf.push_str(&inside.replace("\r\n", "\n").replace('\r', "\n"));
                } else {
                    buf.push_str(inside);
                }
                rest = next;
                continue;
            }
            if !tag.starts_with('/') { return None; }
        } else if stack.is_empty() && !chars.trim().is_empty() {
            return None;
        }
        if let Some(comment) = tag.strip_prefix("!--") {
            let (inside, next) = comment.split_once("-->")?;
            if inside.contains("--") { return None; }
            rest = next;
            continue;
        }
        if tag.starts_with('?') {
            // Accept a prologue only; never reinterpret data inside a text.
            if saw_root { return None; }
            rest = tag.split_once("?>")?.1;
            continue;
        }
        if tag.starts_with('!') { return None; }
        let end = find_tag_end(tag)?;
        let raw = &tag[..end];
        rest = &tag[end+1..];
        if let Some(close) = raw.strip_prefix('/') {
            if stack.pop()? != close.trim_end() { return None; }
            if let Some((main, value)) = text_node.take() {
                lines.push(value, main);
            }
            continue;
        }
        let self_closing = raw.ends_with('/');
        let raw = raw.strip_suffix('/').unwrap_or(raw);
        let n = raw.find(char::is_whitespace).unwrap_or(raw.len());
        let name = &raw[..n];
        if name.is_empty() { return None; }
        let attrs = visual_attrs(&raw[n..])?;
        let attr = |key: &str| attrs.iter().find(|(k,_)| *k == key).map(|(_, v)| v.as_str());
        if stack.is_empty() {
            if name != "toast" || saw_root { return None; }
            saw_root = true;
        } else if name == "visual" {
            if stack.as_slice() != ["toast"] || saw_visual { return None; }
            saw_visual = true;
        } else if name == "binding" {
            let template = attr("template")?;
            if stack.as_slice() != ["toast","visual"] || saw_binding || !main_toast_template(template) { return None; }
            saw_binding = true;
            generic_binding = template == "ToastGeneric";
        } else if name == "text"
            && (stack.as_slice() == ["toast","visual","binding"]
                || (generic_binding && stack.as_slice() == ["toast","visual","binding","group","subgroup"]))
        {
            let main = attr("placement") != Some("attribution");
            if self_closing {
                lines.push(String::new(), main);
            } else {
                text_node = Some((main, String::new()));
            }
        }
        if !self_closing { stack.push(name); }
    }
    (saw_binding && stack.is_empty() && rest.trim().is_empty()).then_some(lines)
}


/// Refuses local-file, drive-path, script, or command-runner URI schemes from toast payloads.
pub fn is_safe_protocol_uri(uri: &str) -> bool {
    if uri.is_empty() || uri.trim() != uri || uri.chars().any(char::is_control) {
        return false;
    }
    let Some((scheme, rest)) = uri.split_once(':') else {
        return false;
    };
    if scheme.len() < 2 || rest.is_empty() {
        return false;
    }
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return false;
    }
    // Known navigation schemes only. An unknown custom scheme can run an
    // arbitrary registered handler; prefer the original Windows card instead.
    matches!(scheme.to_ascii_lowercase().as_str(),
        "https" | "http" | "mailto" | "discord" | "tg" | "telegram" |
        "whatsapp" | "slack" | "msteams" | "ms-teams" | "ms-outlook" |
        "ms-settings" | "microsoft-edge" | "onenote"
    )
}

const SECURITY_SOURCE: &str = "Windows.Defender.SecurityCenter";
const SECURITY_PACKAGE: &str = "Microsoft.SecHealthUI_8wekyb3d8bbwe";
const STORE_SOURCE: &str = "Microsoft.WindowsStore_8wekyb3d8bbwe!App";
const STORE_PACKAGE: &str = "Microsoft.WindowsStore_8wekyb3d8bbwe";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProtocolTarget<'a> {
    Default,
    Package(&'a str),
}

// A provider-specific URI is a candidate only for this fixed package. It
// must never reach ShellExecute or be retried using a default association.
fn system_navigation_package(uri: &str) -> Option<&'static str> {
    if uri.len() > 2048 || uri.chars().any(|c| c.is_control() || c.is_whitespace()) { return None; }
    let (scheme, rest) = uri.split_once(':')?;
    if scheme.eq_ignore_ascii_case("windowsdefender") {
        let page = if rest.is_empty() { "" } else { rest.strip_prefix("//")? };
        let page = page.strip_prefix('/').unwrap_or(page);
        // Only a local Windows Security navigation page. No userinfo/port,
        // query/fragment/arguments, escapes, traversal or nested protocols.
        if !page.is_empty() && !page.split('/').all(|part| !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')) { return None; }
        return Some(SECURITY_PACKAGE);
    }
    if !scheme.eq_ignore_ascii_case("ms-windows-store") { return None; }
    let body = rest.strip_prefix("//")?;
    let (page, query) = body.split_once('?').map_or((body,None), |(p,q)|(p,Some(q)));
    let page = page.strip_suffix('/').unwrap_or(page).to_ascii_lowercase();
    let ok = match (page.as_str(),query) {
        ("home" | "mylibrary" | "settings" | "downloadsandupdates", None) => true,
        ("pdp",Some(q)) => q.split_once('=').is_some_and(|(k,v)| k.eq_ignore_ascii_case("ProductId")
            && !v.is_empty() && v.len() <= 64 && v.bytes().all(|b| b.is_ascii_alphanumeric())),
        ("navigatetopage",Some(q)) => q.split_once('=').is_some_and(|(k,v)| k.eq_ignore_ascii_case("Id")
            && ["Home","Gaming","Entertainment","Productivity","LOB"].iter().any(|p| v.eq_ignore_ascii_case(p))),
        _ => false,
    };
    ok.then_some(STORE_PACKAGE)
}

fn protocol_target<'a>(uri: &str, explicit: Option<&'a str>, source: &str, handler: &str) -> Option<ProtocolTarget<'a>> {
    if let Some(required) = system_navigation_package(uri) {
        if explicit.is_some_and(|p| !p.eq_ignore_ascii_case(required)) { return None; }
        let verified = if required == SECURITY_PACKAGE {
            source.eq_ignore_ascii_case(SECURITY_SOURCE) && handler.eq_ignore_ascii_case("app:system")
        } else {
            source.eq_ignore_ascii_case(STORE_SOURCE) || explicit.is_some()
        };
        return verified.then_some(ProtocolTarget::Package(required));
    }
    is_safe_protocol_uri(uri).then_some(explicit.map_or(ProtocolTarget::Default, ProtocolTarget::Package))
}

/// Parses `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}` (braces optional).
pub fn parse_guid(s: &str) -> Option<GUID> {
    let s = s.trim();
    let s = s.strip_prefix('{').and_then(|r| r.strip_suffix('}')).unwrap_or(s);
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 5 || [parts[0].len(), parts[1].len(), parts[2].len(), parts[3].len(), parts[4].len()] != [8, 4, 4, 4, 12] {
        return None;
    }
    let data1 = u32::from_str_radix(parts[0], 16).ok()?;
    let data2 = u16::from_str_radix(parts[1], 16).ok()?;
    let data3 = u16::from_str_radix(parts[2], 16).ok()?;
    let p3 = u16::from_str_radix(parts[3], 16).ok()?;
    let p4 = u64::from_str_radix(parts[4], 16).ok()?;
    let d4 = [(p3 >> 8) as u8, p3 as u8, (p4 >> 40) as u8, (p4 >> 32) as u8, (p4 >> 24) as u8, (p4 >> 16) as u8, (p4 >> 8) as u8, p4 as u8];
    Some(GUID::from_values(data1, data2, data3, d4))
}

pub fn format_guid_braced(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1, g.data2, g.data3, g.data4[0], g.data4[1], g.data4[2], g.data4[3], g.data4[4], g.data4[5], g.data4[6], g.data4[7]
    )
}

/// Only the original opaque body launch arguments are passed to COM.
pub fn choose_com_args(launch_args: Option<&str>) -> Option<String> {
    launch_args.filter(|s| !s.is_empty() && !s.contains('\0')).map(str::to_owned)
}


pub fn is_packaged_aumid(aumid: &str, handler_type: Option<&str>) -> bool {
    handler_type.is_some_and(|h| h.eq_ignore_ascii_case("app:immersive")) || aumid.contains('!')
}

struct ToastMeta {
    payload: String,
    aumid: String,
    handler_type: String,
}

/// Windows store versions can encode XML as UTF-8 or UTF-16. Do not use a
/// lossy conversion for an opaque chat identifier or a URI.
fn decode_toast_payload(bytes: &[u8]) -> Option<String> {
    if bytes.len() > 1024 * 1024 { return None; }
    let utf16le = bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[b'<', 0]);
    let utf16be = bytes.starts_with(&[0xfe, 0xff]) || bytes.starts_with(&[0, b'<']);
    if utf16le || utf16be {
        let body = if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) { &bytes[2..] } else { bytes };
        if body.len() % 2 != 0 { return None; }
        let words = body.chunks_exact(2).map(|b| if utf16le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) }).collect::<Vec<_>>();
        let s = String::from_utf16(&words).ok()?;
        return Some(s.trim_end_matches('\0').to_string());
    }
    let s = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes)).ok()?;
    Some(s.trim_end_matches('\0').to_string())
}

struct ComApartmentGuard(bool);

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// The displayed notification must still exist with the very same identity and content.
fn matches_current(expected: &NotifItem, current: &NotifItem) -> bool {
    let same_sender = if !expected.aumid.is_empty() {
        expected.aumid.eq_ignore_ascii_case(&current.aumid)
    } else {
        current.aumid.is_empty() && !expected.app.trim().is_empty() && expected.app == current.app
    };
    expected.id == current.id
        && same_sender
        && expected.at_ms == current.at_ms
        && expected.title == current.title && expected.body == current.body
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LiveState {
    /// Listener confirms the exact displayed notification is still active.
    Exact,
    /// Access is allowed and the toast vanished (e.g. transient banner expired)
    /// without its ID being reused by a different notification.
    Expired,
    /// Access denied/unavailable, missing sender identity, or ID now belongs to another toast.
    Blocked,
}

fn classify_live_state(access_ok: bool, expected: &NotifItem, current: Option<&NotifItem>) -> LiveState {
    if !access_ok || (expected.aumid.is_empty() && expected.app.trim().is_empty()) {
        return LiveState::Blocked;
    }
    match current {
        Some(item) if matches_current(expected, item) => LiveState::Exact,
        Some(_) => LiveState::Blocked,
        None => LiveState::Expired,
    }
}

fn access_allowed(listener: &UserNotificationListener) -> bool {
    match listener.GetAccessStatus().ok() {
        Some(UserNotificationListenerAccessStatus::Allowed) => true,
        Some(UserNotificationListenerAccessStatus::Unspecified) if super::listener::has_package_identity() => {
            let Ok(op) = listener.RequestAccessAsync() else { return false };
            let deadline = Instant::now() + Duration::from_millis(1500);
            bounded_complete(|| op.Status().ok(), || { let _ = op.Cancel(); }, deadline)
                && op.GetResults().ok() == Some(UserNotificationListenerAccessStatus::Allowed)
        }
        _ => false,
    }
}

fn fetch_current_notification(listener: &UserNotificationListener, id: u32) -> Option<NotifItem> {
    if let Ok(n) = listener.GetNotification(id)
        && let Ok(item) = super::listener::to_item(&n)
    {
        return Some(item);
    }
    let op = listener.GetNotificationsAsync(NotificationKinds::Toast).ok()?;
    let deadline = Instant::now() + Duration::from_millis(1500);
    if !bounded_complete(|| op.Status().ok(), || { let _ = op.Cancel(); }, deadline) {
        return None;
    }
    let list = op.GetResults().ok()?;
    list.into_iter()
        .find(|n| n.Id().ok() == Some(id))
        .and_then(|n| super::listener::to_item(&n).ok())
}

fn live_state(listener: &UserNotificationListener, expected: &NotifItem) -> LiveState {
    let ok = access_allowed(listener);
    let current = ok.then(|| fetch_current_notification(listener, expected.id)).flatten();
    classify_live_state(ok, expected, current.as_ref())
}

fn current_item(listener: &UserNotificationListener, expected: &NotifItem) -> bool {
    live_state(listener, expected) == LiveState::Exact
}

/// Only a deliberate click starts a request. Keep a single flight to avoid
/// activating the same toast twice (double click / repeated keyboard input).
static OPENING: AtomicBool = AtomicBool::new(false);
struct OpenGuard;
impl Drop for OpenGuard {
    fn drop(&mut self) { OPENING.store(false, Ordering::Release); }
}

#[cfg(test)]
thread_local! {
    static QA_OPENED: std::cell::RefCell<Option<Vec<NotifItem>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn qa_begin() {
    QA_OPENED.with(|s| assert!(s.replace(Some(Vec::new())).is_none()));
}
#[cfg(test)]
pub(crate) fn qa_end() -> Vec<NotifItem> {
    QA_OPENED.with(|s| s.replace(None).expect("QA capture not started"))
}

/// Maps well-known Windows system notification AUMIDs to their official
/// built-in Settings, Explorer, or Windows Security navigation destination.
/// Win11-only Settings pages are gated via `is_win11` with Windows 10 (19041+)
/// fallbacks per contributor rule 7.
fn system_toast_destination(aumid: &str, is_win11: bool) -> Option<SystemToastTarget> {
    let lower = aumid.to_ascii_lowercase();
    if lower == "windows.defender"
        || lower.starts_with("windows.defender.")
        || lower.starts_with("windows.systemtoast.securitycenter")
    {
        Some(SystemToastTarget::PackageUri { uri: "windowsdefender://", package: SECURITY_PACKAGE })
    } else if lower.starts_with("windows.systemtoast.securityandmaintenance") {
        Some(SystemToastTarget::SettingsUri("ms-settings:windowsdefender"))
    } else if lower.starts_with("windows.systemtoast.windowsupdate") {
        Some(SystemToastTarget::SettingsUri("ms-settings:windowsupdate"))
    } else if lower.starts_with("windows.systemtoast.bluetooth") || lower.starts_with("windows.systemtoast.bth") {
        Some(SystemToastTarget::SettingsUri("ms-settings:bluetooth"))
    } else if lower.starts_with("windows.systemtoast.storagesense")
        || lower.starts_with("windows.systemtoast.lowdisk")
        || lower.starts_with("windows.systemtoast.storsvc")
    {
        Some(SystemToastTarget::SettingsUri("ms-settings:storagesense"))
    } else if lower.starts_with("windows.systemtoast.display") {
        Some(SystemToastTarget::SettingsUri("ms-settings:display"))
    } else if lower.starts_with("windows.systemtoast.autoplay") {
        Some(SystemToastTarget::SettingsUri("ms-settings:autoplay"))
    } else if lower.starts_with("windows.systemtoast.print") {
        Some(SystemToastTarget::SettingsUri("ms-settings:printers"))
    } else if lower.starts_with("windows.systemtoast.notifications")
        || lower.starts_with("windows.systemtoast.softlanding")
        || lower.starts_with("windows.systemtoast.windowstip")
        || lower.starts_with("windows.systemtoast.suggestedactions")
    {
        Some(SystemToastTarget::SettingsUri("ms-settings:notifications"))
    } else if lower.starts_with("windows.systemtoast.startupapp") {
        Some(SystemToastTarget::SettingsUri("ms-settings:startupapps"))
    } else if lower.starts_with("windows.systemtoast.wi-fi")
        || lower.starts_with("windows.systemtoast.wifi")
        || lower.starts_with("windows.systemtoast.network")
    {
        Some(SystemToastTarget::SettingsUri("ms-settings:network-wifi"))
    } else if lower.starts_with("windows.systemtoast.rast") {
        Some(SystemToastTarget::SettingsUri("ms-settings:network-vpn"))
    } else if lower.starts_with("windows.systemtoast.wwansvc") {
        Some(SystemToastTarget::SettingsUri("ms-settings:network-cellular"))
    } else if lower.starts_with("windows.systemtoast.usb")
        || lower.starts_with("windows.systemtoast.device")
        || lower.starts_with("windows.systemtoast.nfp")
    {
        if lower.starts_with("windows.systemtoast.deviceenrollment")
            || lower.starts_with("windows.systemtoast.devicemanagement")
        {
            Some(SystemToastTarget::SettingsUri("ms-settings:workplace"))
        } else {
            Some(SystemToastTarget::SettingsUri("ms-settings:connecteddevices"))
        }
    } else if lower.starts_with("windows.systemtoast.power")
        || lower.starts_with("windows.systemtoast.battery")
        || lower.starts_with("windows.systemtoast.presencesensing")
    {
        Some(SystemToastTarget::SettingsUri("ms-settings:powersleep"))
    } else if lower.starts_with("windows.systemtoast.sound")
        || lower.starts_with("windows.systemtoast.audio")
        || lower.starts_with("windows.systemtoast.defaultaudioendpoint")
        || lower == "windows.system.audio"
    {
        Some(SystemToastTarget::SettingsUri("ms-settings:sound"))
    } else if lower.starts_with("windows.systemtoast.camera") {
        Some(SystemToastTarget::SettingsUri("ms-settings:privacy-webcam"))
    } else if lower.starts_with("windows.systemtoast.location") {
        Some(SystemToastTarget::SettingsUri("ms-settings:privacy-location"))
    } else if lower.starts_with("windows.systemtoast.windowshello") || lower.starts_with("windows.systemtoast.pinconsent") {
        Some(SystemToastTarget::SettingsUri("ms-settings:signinoptions"))
    } else if lower.starts_with("windows.systemtoast.accounthealth") || lower.starts_with("windows.systemtoast.cloudexperiencehost") {
        Some(SystemToastTarget::SettingsUri("ms-settings:accounts"))
    } else if lower.starts_with("windows.systemtoast.backup") {
        Some(SystemToastTarget::SettingsUri("ms-settings:backup"))
    } else if lower.starts_with("windows.systemtoast.backgroundaccess") || lower == "windows.system.appinitiateddownload" {
        Some(SystemToastTarget::SettingsUri("ms-settings:appsfeatures"))
    } else if lower.starts_with("windows.systemtoast.bdeunlock") || lower.starts_with("windows.systemtoast.bitlocker") {
        Some(SystemToastTarget::SettingsUri("ms-settings:deviceencryption"))
    } else if lower.starts_with("windows.systemtoast.calling") {
        Some(SystemToastTarget::SettingsUri("ms-settings:privacy-phonecalls"))
    } else if lower == "windows.systemtoast.explorer" {
        Some(SystemToastTarget::Explorer)
    } else if lower.starts_with("windows.systemtoast.languagesettings") || lower == "microsoft.windows.inputswitchtoasthandler" {
        Some(SystemToastTarget::SettingsUri("ms-settings:regionlanguage"))
    } else if lower.starts_with("windows.systemtoast.timezonechange") {
        Some(SystemToastTarget::SettingsUri("ms-settings:dateandtime"))
    } else if lower.starts_with("windows.systemtoast.share")
        || lower.starts_with("windows.system.nearshare")
        || lower.starts_with("windows.system.shareexperience")
    {
        Some(SystemToastTarget::SettingsUri("ms-settings:crossdevice"))
    } else if lower.starts_with("windows.system.miracast")
        || lower.starts_with("windows.system.continuum")
        || lower.starts_with("windows.system.dialserver")
    {
        Some(SystemToastTarget::SettingsUri("ms-settings:project"))
    } else if lower.starts_with("windows.systemtoast.fodhelper") {
        Some(SystemToastTarget::SettingsUri("ms-settings:optionalfeatures"))
    } else if lower.starts_with("windows.systemtoast.enterprisedataprotection") {
        Some(SystemToastTarget::SettingsUri("ms-settings:workplace"))
    } else if lower.starts_with("windows.systemtoast.compat") || lower.starts_with("windows.systemtoast.serviceinitiatedhealing") {
        Some(SystemToastTarget::SettingsUri("ms-settings:troubleshoot"))
    } else if lower == "microsoft.windows.dynamiclightingtoasthandler" {
        Some(SystemToastTarget::SettingsUri(if is_win11 { "ms-settings:personalization-lighting" } else { "ms-settings:personalization" }))
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SystemToastTarget {
    PackageUri { uri: &'static str, package: &'static str },
    SettingsUri(&'static str),
    Explorer,
}

/// Opens a clicked notification using the most specific safe contract Windows
/// exposes for its sender:
/// 1. Original toast payload activation (verified protocol URI, COM
///    `INotificationActivationCallback`, or packaged `IApplicationActivationManager`
///    with the original `launch` arguments).
/// 2. Verified sender app activation (official system-toast Settings/Explorer
///    route, bringing an existing window of the verified sender to the
///    foreground, or activating/launching the verified AUMID / packaged family
///    sibling / unambiguous AppsFolder or Start Menu entry via Windows Shell).
///
/// Never invents guessed targets, never executes unsafe URI schemes, and never
/// falls back to opening Windows' own Notification Center panel.
pub fn open(expected: NotifItem, tx: EventSender) {
    #[cfg(test)]
    if QA_OPENED.with(|s| {
        if let Some(items) = s.borrow_mut().as_mut() { items.push(expected.clone()); true } else { false }
    }) { return; }
    if OPENING.swap(true, Ordering::AcqRel) { return; }
    // Grant foreground activation on the UI thread while handling the user's
    // click, before handing off to the background worker.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let fail_tx = tx.clone();
    let spawned = std::thread::Builder::new().name("notif-open".into()).spawn(move || {
        let _busy = OpenGuard;
        let _com = ComApartmentGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok() });
        let listener = UserNotificationListener::Current().ok();
        if let Some(listener) = listener.as_ref() {
            let state = live_state(listener, &expected);
            let mut opened = false;
            let mut effective = expected.clone();
            // Tier 1: exact original toast payload activation (only while the
            // exact displayed notification is still live in Windows).
            if state == LiveState::Exact
                && let Some(meta) = read_toast_meta(&expected)
            {
                if effective.aumid.is_empty() && !meta.aumid.is_empty() {
                    effective.aumid = meta.aumid.clone();
                }
                if current_item(listener, &expected) && activate_exact(&effective, &meta) {
                    opened = true;
                    log::debug("notifications: original activation dispatched");
                }
            }
            // Tier 2: verified sender app activation (focus existing window or
            // activate the sender's registered AUMID / official system settings).
            // Permitted for exact live toasts and just-expired banners whose ID
            // was not reused; strictly refused when access is denied or ID reused.
            if !opened
                && matches!(state, LiveState::Exact | LiveState::Expired)
                && live_state(listener, &expected) != LiveState::Blocked
                && activate_sender_app(&effective)
            {
                opened = true;
                log::debug("notifications: sender app activated");
            }
            if opened {
                if state == LiveState::Exact {
                    let _ = listener.RemoveNotification(expected.id);
                }
                tx.send(AppEvent::NotificationOpened(expected.key()));
                return;
            }
        }
        tx.send(AppEvent::NotificationOpenUnavailable);
        log::debug("notifications: activation unavailable");
    });
    if spawned.is_err() {
        OPENING.store(false, Ordering::Release);
        fail_tx.send(AppEvent::NotificationOpenUnavailable);
    }
}

/// Exact payload activation when the WinRT listener AUMID and DB row agree.
fn activate_exact(expected: &NotifItem, meta: &ToastMeta) -> bool {
    if !expected.aumid.eq_ignore_ascii_case(&meta.aumid) { return false; }
    let Some(activation) = parse_toast_xml(&meta.payload) else { return false; };
    match activation {
        ToastActivation::Protocol(uri) => activate_protocol(&uri, None, meta),
        ToastActivation::TargetedProtocol { uri, package } => activate_protocol(&uri, Some(&package), meta),
        ToastActivation::Foreground(args) => {
            let aumid = &expected.aumid;
            let packaged = is_packaged_aumid(aumid, Some(&meta.handler_type));
            let explicit_args = choose_com_args(args.as_deref());
            // 1. Registered COM toast activator (Win32 / MSIX desktop bridge).
            let clsid = if packaged {
                find_packaged_toast_activator_clsid(aumid)
                    .or_else(|| find_toast_activator_clsid(aumid))
            } else {
                find_toast_activator_clsid(aumid)
            };
            if let Some(clsid) = clsid
                && activate_desktop_com(&clsid, aumid, explicit_args.as_deref())
            {
                return true;
            }
            // 2. Pure UWP / WinUI / MSIX packaged app without a Win32 COM server:
            //    deliver the original launch arguments via IApplicationActivationManager.
            if packaged && os_shell::activate_app_with_args(aumid, explicit_args.as_deref()) {
                return true;
            }
            false
        }
    }
}

/// Extracts the base AUMID prefix for multi-profile desktop/browser AUMIDs
/// (e.g. `Chrome.UserData.Profile1` -> `Chrome`, `MSEdge.ABCDEF` -> `MSEdge`).
fn base_aumid_prefix(aumid: &str) -> Option<&str> {
    if aumid.contains('!') || aumid.contains('\\') || aumid.contains(':') {
        return None;
    }
    let (head, tail) = aumid.split_once('.')?;
    (head.len() >= 3 && !tail.is_empty()).then_some(head)
}

/// Whether `path` is a known headless toast/updater helper binary that should
/// not be launched directly as a GUI app fallback.
fn is_headless_helper_exe(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            matches!(lower.as_str(), "notification_helper.exe" | "snoretoast.exe" | "wintoast.exe" | "update.exe")
        })
}

/// Parses an executable path from a COM `LocalServer32` command string
/// (handling `"C:\...\app.exe" /flags` and unquoted `C:\...\app.exe /flags`).
fn parse_local_server_exe(cmd: &str) -> Option<&str> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let exe = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split_once('"')?.0.trim()
    } else if trimmed.to_ascii_lowercase().ends_with(".exe") {
        trimmed
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let idx = lower.find(".exe")?;
        let end = idx + 4;
        if trimmed.as_bytes().get(end).is_some_and(|b| !b.is_ascii_whitespace()) {
            return None;
        }
        &trimmed[..end]
    };
    (exe.to_ascii_lowercase().ends_with(".exe") && Path::new(exe).is_absolute()).then_some(exe)
}

/// Activates the verified notification sender app (`expected.aumid` / `expected.app`)
/// when no payload-specific deep-link or COM callback handled the click.
fn activate_sender_app(expected: &NotifItem) -> bool {
    let aumid = expected.aumid.trim();
    if aumid.contains('\0') {
        return false;
    }
    // 1. Official Windows system toast destinations (Windows Update, Security, Bluetooth, etc.).
    if !aumid.is_empty()
        && let Some(target) = system_toast_destination(aumid, crate::support::is_windows_11())
    {
        return match target {
            SystemToastTarget::PackageUri { uri, package } => {
                Uri::CreateUri(&HSTRING::from(uri)).ok().is_some_and(|parsed| launch_targeted_protocol(&parsed, package))
            }
            SystemToastTarget::SettingsUri(uri) => launch_protocol(uri),
            SystemToastTarget::Explorer => os_shell::launch("explorer.exe"),
        };
    }

    // Collect verified identity clues from Windows registry, AppsFolder, and Start Menu.
    let reg_display = (!aumid.is_empty()).then(|| registry_aumid_display_name(aumid)).flatten();
    let display_name = reg_display
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let app = expected.app.trim();
            (!app.is_empty()).then_some(app)
        });
    let base_aumid = base_aumid_prefix(aumid).filter(|base| os_shell::valid_app_id(base) && os_shell::opens(&format!("{}{base}", os_shell::APPS_FOLDER_SHELL)));
    let packaged_family = aumid.split_once('!').map(|(f, _)| f).filter(|f| !f.is_empty());

    // Resolve an installed `shell:AppsFolder` entry for sibling packaged apps
    // (`AppListEntry="none"`), multi-profile desktop AUMIDs, or hashed AUMIDs
    // whose Windows DisplayName matches one unique installed app.
    let resolved_apps_id = if !aumid.is_empty() && os_shell::valid_app_id(aumid) && os_shell::opens(&format!("{}{aumid}", os_shell::APPS_FOLDER_SHELL)) {
        Some(aumid.to_string())
    } else if let Some(base) = base_aumid {
        Some(base.to_string())
    } else if let Some(family) = packaged_family {
        os_shell::find_apps_folder_by_family(family)
    } else {
        display_name.and_then(os_shell::find_apps_folder_by_name)
    };

    let unique_name_shortcut = display_name.and_then(find_unique_shortcut_by_name);
    let resolved_exe = resolve_sender_exe(aumid, base_aumid, resolved_apps_id.as_deref(), unique_name_shortcut.as_deref(), display_name);
    let focus_aumid = if !aumid.is_empty() { aumid } else { resolved_apps_id.as_deref().unwrap_or("") };

    // 2. Focus an existing top-level window of the exact sender (no duplicate instances).
    if win_facts::focus_app_window(focus_aumid, resolved_exe.as_deref(), display_name) {
        return true;
    }

    // 3. Activate or launch the verified installed target via Windows Shell.
    if !aumid.is_empty() && os_shell::valid_app_id(aumid) && os_shell::launch_app(aumid) {
        return true;
    }
    if let Some(alt_id) = resolved_apps_id.as_deref().filter(|id| !id.eq_ignore_ascii_case(aumid))
        && os_shell::launch_app(alt_id)
    {
        return true;
    }
    if !aumid.is_empty()
        && let Some(shortcut) = find_shortcut_for_aumid(aumid)
        && os_shell::launch(&shortcut.to_string_lossy())
    {
        return true;
    }
    if let Some(base) = base_aumid
        && let Some(shortcut) = find_shortcut_for_aumid(base)
        && os_shell::launch(&shortcut.to_string_lossy())
    {
        return true;
    }
    if let Some(shortcut) = unique_name_shortcut
        && os_shell::launch(&shortcut.to_string_lossy())
    {
        return true;
    }
    if let Some(exe) = resolved_exe.filter(|p| !is_headless_helper_exe(p) && Path::new(p).is_file())
        && os_shell::launch(&exe)
    {
        return true;
    }
    false
}

/// Extracts an absolute `.exe` path from an `AppUserModelId\IconUri` registry
/// value (handling optional outer quotes and `,resourceIndex` suffixes).
fn parse_exe_from_icon_uri(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let unquoted = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(trimmed).trim();
    let path = match unquoted.rsplit_once(',') {
        Some((head, idx)) if !idx.is_empty() && idx.strip_prefix('-').unwrap_or(idx).bytes().all(|b| b.is_ascii_digit()) => head.trim(),
        _ => unquoted,
    };
    if path.is_empty() || path.chars().any(char::is_control) {
        return None;
    }
    if path.to_ascii_lowercase().ends_with(".exe") && Path::new(path).is_absolute() {
        Some(path)
    } else {
        None
    }
}

/// Resolves the executable path associated with a verified sender AUMID, if any.
fn resolve_sender_exe(
    aumid: &str,
    base_aumid: Option<&str>,
    resolved_apps_id: Option<&str>,
    unique_name_shortcut: Option<&Path>,
    display_name: Option<&str>,
) -> Option<String> {
    if !aumid.is_empty()
        && let Some(path) = os_shell::program_of_app(aumid)
    {
        return Some(path);
    }
    if let Some(alt_id) = resolved_apps_id.filter(|id| !id.eq_ignore_ascii_case(aumid))
        && let Some(path) = os_shell::program_of_app(alt_id)
    {
        return Some(path);
    }
    if aumid.starts_with('{') {
        let expanded = os_shell::expand_known_folder(aumid, os_shell::known_folder);
        if expanded != aumid && expanded.to_ascii_lowercase().ends_with(".exe") {
            return Some(expanded);
        }
    }
    if aumid.to_ascii_lowercase().ends_with(".exe") && Path::new(aumid).is_absolute() {
        return Some(aumid.to_string());
    }
    if !aumid.is_empty()
        && let Some(path) = find_shortcut_target_exe(aumid)
    {
        return Some(path);
    }
    if let Some(base) = base_aumid
        && let Some(path) = find_shortcut_target_exe(base)
    {
        return Some(path);
    }
    if !aumid.is_empty() {
        let key_path = format!(r"Software\Classes\AppUserModelId\{aumid}");
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(val) = reg_sz(hive, &key_path, "IconUri")
                && let Some(exe) = parse_exe_from_icon_uri(&val)
                && Path::new(exe).is_file()
            {
                return Some(exe.to_string());
            }
        }
        if let Some(clsid) = find_toast_activator_clsid(aumid)
            && let Some(exe) = local_server_exe_for_clsid(&clsid)
        {
            return Some(exe);
        }
    }
    if let Some(lnk) = unique_name_shortcut
        && let Some(path) = shortcut_target_exe(lnk)
    {
        return Some(path);
    }
    if let Some(name) = display_name
        && let Some(exe) = find_app_paths_exe(name)
    {
        return Some(exe);
    }
    None
}

fn registry_aumid_display_name(aumid: &str) -> Option<String> {
    let key_path = format!(r"Software\Classes\AppUserModelId\{aumid}");
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(val) = reg_sz(hive, &key_path, "DisplayName") {
            let trimmed = val.trim();
            // Skip indirect MUI resource strings (`@dll,-id`).
            if !trimmed.is_empty() && !trimmed.starts_with('@') {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn local_server_exe_for_clsid(clsid: &GUID) -> Option<String> {
    let braced = format_guid_braced(clsid);
    let subkey = format!(r"Software\Classes\CLSID\{braced}\LocalServer32");
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(cmd) = reg_sz(hive, &subkey, "")
            && let Some(exe) = parse_local_server_exe(&cmd)
            && Path::new(exe).is_file()
        {
            return Some(exe.to_string());
        }
    }
    None
}

fn find_app_paths_exe(name: &str) -> Option<String> {
    let compact: String = name.trim().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect();
    if compact.len() < 3 || compact.len() > 64 {
        return None;
    }
    let subkey = format!(r"Software\Microsoft\Windows\CurrentVersion\App Paths\{compact}.exe");
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(val) = reg_sz(hive, &subkey, "") {
            let unquoted = val.trim().trim_matches('"');
            if unquoted.to_ascii_lowercase().ends_with(".exe") && Path::new(unquoted).is_file() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

fn activate_protocol(uri: &str, explicit: Option<&str>, meta: &ToastMeta) -> bool {
    let Some(target) = protocol_target(uri, explicit, &meta.aumid, &meta.handler_type) else { return false; };
    let Ok(parsed) = Uri::CreateUri(&HSTRING::from(uri)) else { return false; };
    let Some((scheme, _)) = uri.split_once(':') else { return false; };
    if !parsed.SchemeName().is_ok_and(|s| s.to_string_lossy().eq_ignore_ascii_case(scheme)) { return false; }
    match target {
        ProtocolTarget::Default => launch_protocol(uri),
        ProtocolTarget::Package(package) => launch_targeted_protocol(&parsed, package),
    }
}

fn bounded_complete(mut status: impl FnMut() -> Option<AsyncStatus>, cancel: impl FnOnce(), end: Instant) -> bool {
    loop {
        match status() {
            Some(AsyncStatus::Completed) => return true,
            Some(AsyncStatus::Started) if Instant::now() < end => std::thread::sleep(Duration::from_millis(15)),
            Some(AsyncStatus::Started) => { cancel(); return false; }
            _ => return false,
        }
    }
}

fn launch_if_available(result: Option<LaunchQuerySupportStatus>, launch: impl FnOnce() -> bool) -> bool {
    result == Some(LaunchQuerySupportStatus::Available) && launch()
}

fn launch_targeted_protocol(uri: &Uri, package: &str) -> bool {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let pfn = HSTRING::from(package);
    let Ok(q) = Launcher::QueryUriSupportWithPackageFamilyNameAsync(uri, LaunchQuerySupportType::Uri, &pfn) else { return false; };
    let deadline = Instant::now() + Duration::from_secs(3);
    if !bounded_complete(|| q.Status().ok(), || { let _ = q.Cancel(); }, deadline) { return false; }
    launch_if_available(q.GetResults().ok(), || {
        let Ok(options) = LauncherOptions::new() else { return false; };
        if options.SetTargetApplicationPackageFamilyName(&pfn).is_err() || options.SetDisplayApplicationPicker(false).is_err() { return false; }
        let Ok(op) = Launcher::LaunchUriWithOptionsAsync(uri, &options) else { return false; };
        bounded_complete(|| op.Status().ok(), || { let _ = op.Cancel(); }, deadline) && op.GetResults().unwrap_or(false)
    })
}



fn launch_protocol(uri: &str) -> bool {
    if !is_safe_protocol_uri(uri) {
        return false;
    }
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let file = HSTRING::from(uri);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("open"),
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        ShellExecuteExW(&mut info).is_ok()
    }
}

/// A hung out-of-process activator must not monopolize notification clicks.
/// Cancel COM calls after a bounded interval; never retry a different action
/// after uncertain delivery. Join the watchdog before its thread ID can be reused.
struct ComDeadline {
    done: Option<std::sync::mpsc::Sender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl ComDeadline {
    fn start() -> Option<Self> {
        unsafe { CoEnableCallCancellation(None) }.ok()?;
        let thread_id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let (done, rx) = std::sync::mpsc::channel();
        let worker = std::thread::Builder::new().name("notif-com-deadline".into()).spawn(move || {
            if rx.recv_timeout(Duration::from_secs(3)).is_err() {
                let guard = ComApartmentGuard(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() });
                let _ = unsafe { CoCancelCall(thread_id, 0) };
                drop(guard);
            }
        });
        match worker {
            Ok(worker) => Some(Self { done: Some(done), worker: Some(worker) }),
            Err(_) => { let _ = unsafe { CoDisableCallCancellation(None) }; None }
        }
    }
}
impl Drop for ComDeadline {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() { let _ = done.send(()); }
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
        let _ = unsafe { CoDisableCallCancellation(None) };
    }
}

fn activate_desktop_com(clsid: &GUID, aumid: &str, args: Option<&str>) -> bool {
    let _deadline = ComDeadline::start();
    unsafe {
        // Proxy activators (e.g. browser `notification_helper.exe`) hand off
        // activation to another process over IPC; unlock foreground for both
        // the proxy and its target app.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let Ok(cb) = CoCreateInstance::<_, INotificationActivationCallback>(clsid, None, CLSCTX_LOCAL_SERVER) else {
            return false;
        };
        let _ = CoAllowSetForegroundWindow(&cb, None);
        dispatch_callback(&cb, aumid, args.unwrap_or(""))
    }
}

fn dispatch_callback(cb: &INotificationActivationCallback, aumid: &str, args: &str) -> bool {
    unsafe { cb.Activate(&HSTRING::from(aumid), &HSTRING::from(args), &[]).is_ok() }
}

fn find_packaged_toast_activator_clsid(aumid: &str) -> Option<GUID> {
    let (family, app_id) = aumid.split_once('!')?;
    if family.is_empty() || app_id.is_empty() {
        return None;
    }
    let family_h = HSTRING::from(family);
    let mut count = 0u32;
    let mut buf_len = 0u32;
    let rc = unsafe { GetPackagesByPackageFamily(&family_h, &mut count, None, &mut buf_len, None) };
    if rc != ERROR_INSUFFICIENT_BUFFER || count == 0 || buf_len == 0 {
        return None;
    }
    let mut ptrs = vec![PWSTR::null(); count as usize];
    let mut chars = vec![0u16; buf_len as usize];
    let rc = unsafe { GetPackagesByPackageFamily(&family_h, &mut count, Some(ptrs.as_mut_ptr()), &mut buf_len, Some(PWSTR(chars.as_mut_ptr()))) };
    if rc != ERROR_SUCCESS {
        return None;
    }
    for p in ptrs.into_iter().take(count as usize) {
        let Ok(full_name) = (unsafe { p.to_string() }) else { continue };
        if let Some(dir) = package_path_by_full_name(&full_name)
            && let Ok(xml) = std::fs::read_to_string(dir.join("AppxManifest.xml"))
            && let Some(clsid) = parse_manifest_toast_activator_clsid(&xml, app_id)
        {
            return Some(clsid);
        }
    }
    None
}

fn package_path_by_full_name(full_name: &str) -> Option<PathBuf> {
    let full_h = HSTRING::from(full_name);
    let mut len = 0u32;
    if unsafe { GetPackagePathByFullName(&full_h, &mut len, None) } != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    if unsafe { GetPackagePathByFullName(&full_h, &mut len, Some(PWSTR(buf.as_mut_ptr()))) } != ERROR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
}

fn find_toast_activator_clsid(aumid: &str) -> Option<GUID> {
    if aumid.is_empty() || aumid.contains('\0') {
        return None;
    }
    let key_path = format!(r"Software\Classes\AppUserModelId\{aumid}");
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Some(val) = reg_sz(hive, &key_path, "CustomActivator")
            && let Some(g) = parse_guid(&val)
        {
            return Some(g);
        }
    }
    for folder_id in [FOLDERID_Programs, FOLDERID_CommonPrograms] {
        if let Some(root) = known_folder_path(&folder_id)
            && let Some(g) = find_shortcut_activator(&root, aumid, 0)
        {
            return Some(g);
        }
    }
    None
}

fn reg_sz(hive: HKEY, subkey: &str, value: &str) -> Option<String> {
    let mut len = 0u32;
    let subkey_h = HSTRING::from(subkey);
    let value_h = HSTRING::from(value);
    let ok = unsafe { RegGetValueW(hive, &subkey_h, &value_h, RRF_RT_REG_SZ, None, None, Some(&mut len)) };
    if ok != ERROR_SUCCESS || len < 2 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2)];
    let ok = unsafe { RegGetValueW(hive, &subkey_h, &value_h, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    if ok != ERROR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn known_folder_path(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

fn find_shortcut_activator(dir: &Path, aumid: &str, depth: usize) -> Option<GUID> {
    if depth > START_MENU_DEPTH {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(g) = find_shortcut_activator(&path, aumid, depth + 1) {
                return Some(g);
            }
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && let Some(g) = shortcut_activator_if_matches(&path, aumid)
        {
            return Some(g);
        }
    }
    None
}

fn find_shortcut_for_aumid(aumid: &str) -> Option<PathBuf> {
    for folder_id in [FOLDERID_Programs, FOLDERID_CommonPrograms] {
        if let Some(root) = known_folder_path(&folder_id)
            && let Some(path) = find_shortcut_path_in(&root, aumid, 0)
        {
            return Some(path);
        }
    }
    None
}

fn find_shortcut_path_in(dir: &Path, aumid: &str, depth: usize) -> Option<PathBuf> {
    if depth > START_MENU_DEPTH {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_shortcut_path_in(&path, aumid, depth + 1) {
                return Some(found);
            }
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && shortcut_matches_aumid(&path, aumid)
        {
            return Some(path);
        }
    }
    None
}

fn shortcut_matches_aumid(path: &Path, aumid: &str) -> bool {
    unsafe {
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return false };
        let Ok(file) = link.cast::<IPersistFile>() else { return false };
        if file.Load(&HSTRING::from(path.as_os_str()), STGM_READ).is_err() {
            return false;
        }
        let Ok(store) = link.cast::<IPropertyStore>() else { return false };
        let link_aumid = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok().map(|v| v.to_string()).unwrap_or_default();
        link_aumid.eq_ignore_ascii_case(aumid)
    }
}

fn shortcut_target_exe(lnk: &Path) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let path = String::from_utf16_lossy(&buf[..end]);
        (!path.is_empty()).then_some(path)
    }
}

fn find_shortcut_target_exe(aumid: &str) -> Option<String> {
    let lnk = find_shortcut_for_aumid(aumid)?;
    shortcut_target_exe(&lnk)
}

/// Finds a Start Menu `.lnk` whose filename stem matches `display_name`
/// (case-insensitive), returning `Some` ONLY when unambiguous (every match
/// points to the same target executable or only one `.lnk` exists).
fn find_unique_shortcut_by_name(display_name: &str) -> Option<PathBuf> {
    let want = display_name.trim();
    if want.len() < 2 {
        return None;
    }
    let mut matches = Vec::new();
    for folder_id in [FOLDERID_Programs, FOLDERID_CommonPrograms] {
        if let Some(root) = known_folder_path(&folder_id) {
            collect_shortcuts_by_name(&root, want, 0, &mut matches);
        }
    }
    if matches.len() == 1 {
        return matches.into_iter().next();
    }
    if matches.len() > 1 {
        let first_exe = shortcut_target_exe(&matches[0])?;
        if matches[1..].iter().all(|p| shortcut_target_exe(p).is_some_and(|e| e.eq_ignore_ascii_case(&first_exe))) {
            return Some(matches.remove(0));
        }
    }
    None
}

fn collect_shortcuts_by_name(dir: &Path, want: &str, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > START_MENU_DEPTH || out.len() >= 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_shortcuts_by_name(&path, want, depth + 1, out);
        } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && path.file_stem().and_then(|s| s.to_str()).is_some_and(|stem| stem.trim().eq_ignore_ascii_case(want))
        {
            out.push(path);
        }
    }
}

fn shortcut_activator_if_matches(path: &Path, aumid: &str) -> Option<GUID> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;
        let store: IPropertyStore = link.cast().ok()?;
        let link_aumid = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok().map(|v| v.to_string()).unwrap_or_default();
        if !link_aumid.eq_ignore_ascii_case(aumid) {
            return None;
        }
        let pv = store.GetValue(&PKEY_TOAST_ACTIVATOR_CLSID).ok()?;
        if pv.Anonymous.Anonymous.vt == VT_CLSID {
            let p = pv.Anonymous.Anonymous.Anonymous.puuid;
            if !p.is_null() {
                return Some(*p);
            }
        }
        None
    }
}

// --- Reading Windows' notification store (winsqlite3.dll in System32) ---

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;

struct SqliteApi {
    open_v2: unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int,
    close_v2: unsafe extern "C" fn(*mut c_void) -> c_int,
    busy_timeout: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    prepare_v2: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int,
    bind_int64: unsafe extern "C" fn(*mut c_void, c_int, i64) -> c_int,
    bind_text: unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, Option<unsafe extern "C" fn(*mut c_void)>) -> c_int,
    step: unsafe extern "C" fn(*mut c_void) -> c_int,
    column_blob: unsafe extern "C" fn(*mut c_void, c_int) -> *const c_void,
    column_text: unsafe extern "C" fn(*mut c_void, c_int) -> *const u8,
    column_bytes: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    finalize: unsafe extern "C" fn(*mut c_void) -> c_int,
}

fn sqlite() -> Option<&'static SqliteApi> {
    static API: OnceLock<Option<SqliteApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let module = LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let sym = |name: PCSTR| -> Option<*const c_void> { GetProcAddress(module, name).map(|f| f as *const c_void) };
        Some(SqliteApi {
            open_v2: std::mem::transmute(sym(windows::core::s!("sqlite3_open_v2"))?),
            close_v2: std::mem::transmute(sym(windows::core::s!("sqlite3_close_v2"))?),
            busy_timeout: std::mem::transmute(sym(windows::core::s!("sqlite3_busy_timeout"))?),
            prepare_v2: std::mem::transmute(sym(windows::core::s!("sqlite3_prepare_v2"))?),
            bind_int64: std::mem::transmute(sym(windows::core::s!("sqlite3_bind_int64"))?),
            bind_text: std::mem::transmute(sym(windows::core::s!("sqlite3_bind_text"))?),
            step: std::mem::transmute(sym(windows::core::s!("sqlite3_step"))?),
            column_blob: std::mem::transmute(sym(windows::core::s!("sqlite3_column_blob"))?),
            column_text: std::mem::transmute(sym(windows::core::s!("sqlite3_column_text"))?),
            column_bytes: std::mem::transmute(sym(windows::core::s!("sqlite3_column_bytes"))?),
            finalize: std::mem::transmute(sym(windows::core::s!("sqlite3_finalize"))?),
        })
    })
    .as_ref()
}

struct DbGuard {
    api: &'static SqliteApi,
    db: *mut c_void,
}

impl Drop for DbGuard {
    fn drop(&mut self) {
        if !self.db.is_null() {
            unsafe {
                (self.api.close_v2)(self.db);
            }
        }
    }
}

struct StmtGuard {
    api: &'static SqliteApi,
    stmt: *mut c_void,
}

impl Drop for StmtGuard {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            unsafe {
                (self.api.finalize)(self.stmt);
            }
        }
    }
}

fn read_toast_meta(expected: &NotifItem) -> Option<ToastMeta> {
    let db_path = known_folder_path(&FOLDERID_LocalAppData)?.join(r"Microsoft\Windows\Notifications\wpndatabase.db");
    query_toast_meta(&db_path, expected)
}

fn query_toast_meta(db_path: &Path, expected: &NotifItem) -> Option<ToastMeta> {
    let expected_aumid = &expected.aumid;
    if expected_aumid.contains('\0') { return None; }
    // ArrivalTime is Windows FILETIME (100ns since 1601). Match the exact
    // millisecond from the listener, never an old row with the same ID.
    let arrival = expected.at_ms.checked_mul(10_000)?.checked_add(116_444_736_000_000_000)?;
    let last_tick = arrival.checked_add(9999)?;
    let path_c = CString::new(db_path.to_str()?).ok()?;
    let api = sqlite()?;
    let mut db = std::ptr::null_mut();
    if unsafe { (api.open_v2)(path_c.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) } != SQLITE_OK || db.is_null() {
        if !db.is_null() {
            unsafe {
                (api.close_v2)(db);
            }
        }
        return None;
    }
    let db = DbGuard { api, db };
    unsafe {
        (api.busy_timeout)(db.db, 200);
    }
    let has_aumid = !expected_aumid.is_empty();
    let sql = if has_aumid {
        "SELECT n.Payload, h.PrimaryId, h.HandlerType FROM Notification n INNER JOIN NotificationHandler h ON n.HandlerId = h.RecordId WHERE n.Id = ?1 AND h.PrimaryId = ?2 COLLATE NOCASE AND n.ArrivalTime BETWEEN ?3 AND ?4 AND n.Type IN ('toast', 'toastCondensed') LIMIT 2"
    } else {
        "SELECT n.Payload, h.PrimaryId, h.HandlerType FROM Notification n INNER JOIN NotificationHandler h ON n.HandlerId = h.RecordId WHERE n.Id = ?1 AND n.ArrivalTime BETWEEN ?2 AND ?3 AND n.Type IN ('toast', 'toastCondensed') LIMIT 2"
    };
    let mut stmt = std::ptr::null_mut();
    if unsafe { (api.prepare_v2)(db.db, sql.as_ptr().cast(), sql.len() as c_int, &mut stmt, std::ptr::null_mut()) } != SQLITE_OK || stmt.is_null() {
        return None;
    }
    let stmt = StmtGuard { api, stmt };
    // SQLITE_STATIC: keep the backing string alive until statement finalization.
    let bound = if has_aumid {
        unsafe { (api.bind_int64)(stmt.stmt, 1, i64::from(expected.id)) == SQLITE_OK
            && (api.bind_text)(stmt.stmt, 2, expected_aumid.as_ptr().cast(), expected_aumid.len().try_into().ok()?, None) == SQLITE_OK
            && (api.bind_int64)(stmt.stmt, 3, arrival) == SQLITE_OK
            && (api.bind_int64)(stmt.stmt, 4, last_tick) == SQLITE_OK }
    } else {
        unsafe { (api.bind_int64)(stmt.stmt, 1, i64::from(expected.id)) == SQLITE_OK
            && (api.bind_int64)(stmt.stmt, 2, arrival) == SQLITE_OK
            && (api.bind_int64)(stmt.stmt, 3, last_tick) == SQLITE_OK }
    };
    if !bound {
        return None;
    }
    if unsafe { (api.step)(stmt.stmt) } != SQLITE_ROW {
        return None;
    }
    let payload = unsafe {
        let ptr = (api.column_blob)(stmt.stmt, 0);
        let len = (api.column_bytes)(stmt.stmt, 0);
        if ptr.is_null() || len <= 0 {
            String::new()
        } else {
            let slice = std::slice::from_raw_parts(ptr.cast::<u8>(), len as usize);
            decode_toast_payload(slice)?
        }
    };
    let read_text = |col: c_int| -> String {
        unsafe {
            let ptr = (api.column_text)(stmt.stmt, col);
            let len = (api.column_bytes)(stmt.stmt, col);
            if ptr.is_null() || len <= 0 {
                String::new()
            } else {
                let slice = std::slice::from_raw_parts(ptr, len as usize);
                String::from_utf8_lossy(slice).into_owned()
            }
        }
    };
    let meta = ToastMeta { payload, aumid: read_text(1), handler_type: read_text(2) };
    // Both the timestamp and the visual text must be the same as the card.
    // An ambiguous row or schema mismatch cannot be safely activated.
    if (has_aumid && !meta.aumid.eq_ignore_ascii_case(expected_aumid))
        || meta.aumid.is_empty()
        || !payload_matches(&meta.payload, expected)
        || unsafe { (api.step)(stmt.stmt) } != 101
    {
        return None;
    }
    Some(meta)
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn projects_all_eight_classic_bindings_and_generic_like_listener_main_text() {
        for family in ["ToastText", "ToastImageAndText"] {
            for (suffix, count) in [("01",1),("02",2),("03",2),("04",3)] {
                let main: Vec<_> = ["Subject", "Body & first", "Body second"].into_iter().take(count).map(str::to_owned).collect();
                let tags: String = ["<text id='1'>Subject</text>", "<text id='2'>Body &amp; first</text>", "<text id='3'>Body second</text>"]
                    .into_iter().take(count).collect();
                let image = if family == "ToastImageAndText" { "<image id='1' src='file:///example.png'/>" } else { "" };
                let xml = format!("<toast><visual><binding template='{family}{suffix}'>{image}{tags}</binding></visual></toast>");
                assert_eq!(payload_text_lines(&xml).map(|p| p.main), Some(main), "{family}{suffix}");
            }
        }
        let expected = NotifItem { id: 7, aumid: "QA.Firefox".into(), app: "QA".into(), title: "A < B".into(), body: "One &amp; two\nThree".into(), at_ms: 1234 };
        for template in ["ToastGeneric","ToastImageAndText04"] {
            let xml = format!(r#"<toast launch="action&#10;open&#13;&#10;id&#10;fake%2F42&amp;name=&#x2603;"><visual><binding template="{template}"><text>A &lt; B</text><text>One &amp;amp; two</text><text>Three</text><text placement="attribution">via example.test</text></binding></visual><actions><action content="Do not use" arguments="not-the-body"/></actions></toast>"#);
            assert!(payload_matches(&xml, &expected));
            assert!(payload_matches(&xml, &NotifItem { body: "One &amp; two\nThree\nvia example.test".into(), ..expected.clone() }));
            assert!(!payload_matches(&xml, &NotifItem { body: "One &amp; two\nvia example.test".into(), ..expected.clone() }));
            let Some(ToastActivation::Foreground(args)) = parse_toast_xml(&xml) else { panic!("expected a body callback"); };
            assert_eq!(choose_com_args(args.as_deref()).as_deref(), Some("action\nopen\r\nid\nfake%2F42&name=\u{2603}"));
        }
    }

    #[test]
    fn visual_literal_endings_normalize_before_entity_decode_without_changing_callback_args() {
        let xml = "<toast launch='one\r\ntwo\rthree&#13;four'><visual><binding template='ToastGeneric'><text>Title</text><text>A\r\nB\rC&#13;D&#xD;E</text><text placement='attribution'>by\r\npublisher</text></binding></visual></toast>";
        let expected = NotifItem { id: 8, aumid: "QA".into(), app: "QA".into(),
            title: "Title".into(), body: "A\nB\nC\rD\rE".into(), at_ms: 1234 };
        assert!(payload_matches(xml, &expected));
        assert!(payload_matches(xml, &NotifItem { body: "A\nB\nC\rD\rE\nby\npublisher".into(), ..expected.clone() }));
        assert!(!payload_matches(xml, &NotifItem { body: "A\nB\nC\nD\nE".into(), ..expected }));
        assert_eq!(parse_toast_xml(xml), Some(ToastActivation::Foreground(Some("one\r\ntwo\rthree\rfour".into()))));
    }

    #[test]
    fn refuses_unknown_malformed_ambiguous_or_nonmatching_toast_projection() {
        let expected = NotifItem { id: 7, aumid: "QA.Firefox".into(), app: "QA".into(), title: "Subject".into(), body: "Body".into(), at_ms: 1234 };
        let binding = "<binding template='ToastImageAndText04'><text>Subject</text><text>Body</text><text placement='attribution'>Publisher</text></binding>";
        let good = format!("<toast><visual>{binding}</visual></toast>");
        assert!(payload_matches(&good,&expected));
        for wrong in [
            good.replace("ToastImageAndText04","ToastImageAndText05"),
            good.replace("Body","Other"),
            good.replace("Subject","Other"),
            good.replace("</binding>","</visual>"),
            good.replace("placement='attribution'","placement='attribution' placement='other'"),
            good.replace("placement='attribution'","placement=notquoted"),
            good.replace("Body","Body&unknown;"),
            good.replace("Body","<tag>Body</tag>"),
            good.replace("template=", "template='ToastText02' template="),
            good.replace(binding, &format!("{binding}{binding}")),
            good.replace("<visual>","<extra><visual>").replace("</visual>","</visual></extra>"),
            format!("{good}{good}"),
        ] {
            assert!(!payload_matches(&wrong, &expected));
        }
        let empty = NotifItem { title: String::new(), body: String::new(), ..expected };
        assert!(!payload_matches("<toast><visual><binding template='ToastGeneric'><text placement='attribution'>Label only</text></binding></visual></toast>", &empty));
    }

    #[test]
    fn defender_protocol_requires_system_sender_and_bound_official_package() {
        let target = Some(ProtocolTarget::Package(SECURITY_PACKAGE));
        for v in ["windowsdefender:","windowsdefender://","windowsdefender://threat","WindowsDefender:///network-protection"] {
            assert_eq!(protocol_target(v, None, SECURITY_SOURCE, "app:system"), target);
            assert_eq!(protocol_target(v, Some(SECURITY_PACKAGE), SECURITY_SOURCE, "app:system"), target);
            assert_eq!(protocol_target(v, Some("Other_Fake"), SECURITY_SOURCE, "app:system"), None);
            assert_eq!(protocol_target(v, Some(SECURITY_PACKAGE), "Other", "app:system"), None);
            assert_eq!(protocol_target(v, None, SECURITY_SOURCE, "app:desktop"), None);
            assert!(!is_safe_protocol_uri(v), "a vendor route must never reach the unbound launcher");
        }
        for bad in ["windowsdefender://bad?arg=x", "windowsdefender://bad#fragment","windowsdefender://../x",
            "windowsdefender://a%0Ab", "windowsdefender://a:b", "windowsdefender://a@b", "windowsdefender://a\\b",
            "windowsdefender://a\nb", "windowsdefender:other", " windowsdefender://test", "windowsdefender://file:///C:/"] {
            assert_eq!(protocol_target(bad, Some(SECURITY_PACKAGE), SECURITY_SOURCE, "app:system"), None);
        }
    }

    #[test]
    fn store_supports_only_original_explicit_navigation_never_applaunch_or_install() {
        let target = Some(ProtocolTarget::Package(STORE_PACKAGE));
        for v in ["ms-windows-store://home", "ms-windows-store://downloadsandupdates",
            "ms-windows-store://mylibrary", "ms-windows-store://settings",
            "ms-windows-store://navigatetopage/?Id=Gaming", "ms-windows-store://pdp/?ProductId=9ABCDEF12"] {
            assert_eq!(protocol_target(v, None, STORE_SOURCE, "app:immersive"), target);
            assert_eq!(protocol_target(v, Some(STORE_PACKAGE), "Other", "app:desktop"), target);
            assert_eq!(protocol_target(v, None, "Other", "app:desktop"), None);
            assert_eq!(protocol_target(v, Some("Other_Pkg"), STORE_SOURCE, "app:immersive"), None);
            assert!(!is_safe_protocol_uri(v));
        }
        for bad in ["ms-windows-store://install/?ProductId=9ABC", "ms-windows-store://pdp/?ProductId=A&x=y",
            "ms-windows-store://home@other","ms-windows-store://pdp/?ProductId=%0D","ms-windows-store://../home",
            "codex://unobserved","file:///C:/file","custom:payload"] {
            assert_eq!(protocol_target(bad, Some(STORE_PACKAGE), STORE_SOURCE, "app:immersive"), None);
        }
        assert_eq!(parse_toast_xml("<toast activationType='appLaunch' launch='opaque'/>"), None);
        assert_eq!(parse_toast_xml("<toast activationType='appLaunch' launch='ms-windows-store://home'/>"), None);
        assert_eq!(parse_toast_xml("<toast activationType='protocol' launch='windowsdefender://threat'/>"),
            Some(ToastActivation::Protocol("windowsdefender://threat".into())));
    }

    #[test]
    fn existing_targeted_protocol_requires_positive_registration_and_has_no_retry() {
        let uri = "https://example.test/path";
        assert_eq!(protocol_target(uri, None, "QA", ""), Some(ProtocolTarget::Default));
        assert_eq!(protocol_target(uri, Some("QA_Pkg"), "QA", ""), Some(ProtocolTarget::Package("QA_Pkg")));
        assert!(!launch_if_available(None, || panic!("unknown registration must not launch")));
        assert!(!launch_if_available(Some(LaunchQuerySupportStatus::AppUnavailable), || panic!("unregistered package must not launch")));
        let mut calls = 0;
        assert!(!launch_if_available(Some(LaunchQuerySupportStatus::Available), || { calls += 1; false }));
        assert_eq!(calls, 1, "a failed launch must not try another handler");
    }

    #[test]
    fn parses_protocol_toast_with_xml_entities() {
        let xml = r#"<?xml version="1.0"?><toast activationType="protocol" launch="ms-outlook:toastActivated?a=1&amp;b=2"><visual/></toast>"#;
        assert_eq!(parse_toast_xml(xml), Some(ToastActivation::Protocol("ms-outlook:toastActivated?a=1&b=2".into())));
    }

    #[test]
    fn parses_foreground_toast_with_single_quotes() {
        let xml = r#"<toast launch='action=Click&amp;key=chat%3A123'><visual/></toast>"#;
        assert_eq!(parse_toast_xml(xml), Some(ToastActivation::Foreground(Some("action=Click&key=chat%3A123".into()))));
    }

    #[test]
    fn parses_toast_without_launch_as_foreground_none() {
        let xml = r#"<toast><visual><binding template="ToastGeneric"><text>Hi</text></binding></visual></toast>"#;
        assert_eq!(parse_toast_xml(xml), Some(ToastActivation::Foreground(None)));
    }

    #[test]
    fn skips_comments_and_ignores_unrelated_tags() {
        let xml = r#"<!-- <toast launch="wrong"/> --><toaster/><toast activationType="Protocol" launch="discord://open"><visual/></toast>"#;
        assert_eq!(parse_toast_xml(xml), None);
        assert_eq!(parse_toast_xml("<!-- comment --><toast activationType='protocol' launch='discord://open'/>"), Some(ToastActivation::Protocol("discord://open".into())));
        assert_eq!(parse_toast_xml("<visual/>"), None);
    }

    #[test]
    fn unescapes_numeric_entities() {
        assert_eq!(unescape_xml("a&#38;b&#x26;c&unknown;"), "a&b&c&unknown;");
    }

    #[test]
    fn safe_protocol_uri_allows_app_schemes_and_rejects_dangerous_ones() {
        assert!(is_safe_protocol_uri("ms-outlook:toastActivated?id=1"));
        assert!(is_safe_protocol_uri("discord://-/channels/1/2/3"));
        assert!(is_safe_protocol_uri("https://example.com/msg"));
        assert!(!is_safe_protocol_uri(""));
        assert!(!is_safe_protocol_uri("C:\\Windows\\System32\\calc.exe"));
        assert!(!is_safe_protocol_uri("d:/scripts/run.bat"));
        assert!(!is_safe_protocol_uri("file:///C:/Windows/notepad.exe"));
        assert!(!is_safe_protocol_uri("FILE://server/share/a.exe"));
        assert!(!is_safe_protocol_uri("javascript:alert(1)"));
        assert!(!is_safe_protocol_uri("jscript:alert(1)"));
        assert!(!is_safe_protocol_uri("search:query=foo"));
        assert!(!is_safe_protocol_uri("ms-msdt:/id"));
        assert!(!is_safe_protocol_uri("discord://a\nb"));
        assert!(!is_safe_protocol_uri("not a uri"));
    }

    #[test]
    fn parses_manifest_toast_activator_clsid_for_matching_application() {
        let manifest = r#"<?xml version="1.0" encoding="utf-8"?>
<Package>
  <Applications>
    <Application Id="OtherApp" Executable="other.exe">
      <Extensions>
        <desktop:Extension Category="windows.toastNotificationActivation">
          <desktop:ToastNotificationActivation ToastActivatorCLSID="11111111-1111-1111-1111-111111111111" />
        </desktop:Extension>
      </Extensions>
    </Application>
    <!-- <Application Id="App"><desktop:ToastNotificationActivation ToastActivatorCLSID="22222222-2222-2222-2222-222222222222" /></Application> -->
    <Application Id="App" Executable="WhatsApp.Root.exe">
      <Extensions>
        <desktop:Extension Category="windows.toastNotificationActivation">
          <desktop:ToastNotificationActivation ToastActivatorCLSID="bebd6a5e-1b14-4a57-a195-c772d28b6d15" />
        </desktop:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>"#;
        assert_eq!(parse_manifest_toast_activator_clsid(manifest, "app"), Some(GUID::from_u128(0xbebd6a5e_1b14_4a57_a195_c772d28b6d15)));
        assert_eq!(parse_manifest_toast_activator_clsid(manifest, "Missing"), None);
        assert_eq!(parse_manifest_toast_activator_clsid(manifest, ""), None);
    }

    #[test]
    fn formats_guid_and_preserves_only_explicit_activation_args() {
        let g = GUID::from_u128(0xdc371f17_f2e0_48b1_8381_7ee6aca1320e);
        assert_eq!(format_guid_braced(&g), "{DC371F17-F2E0-48B1-8381-7EE6ACA1320E}");
        assert_eq!(choose_com_args(Some("channel=123")), Some("channel=123".into()));
        assert_eq!(choose_com_args(None), None);
        assert_eq!(choose_com_args(None), None);
        assert_eq!(choose_com_args(Some("")), None);
        assert_eq!(choose_com_args(Some("bad\0arg")), None);
    }

    #[test]
    fn parses_guid_with_or_without_braces() {
        let g = parse_guid("{DC371F17-F2E0-48B1-8381-7EE6ACA1320E}").unwrap();
        assert_eq!(g, GUID::from_u128(0xdc371f17_f2e0_48b1_8381_7ee6aca1320e));
        assert_eq!(parse_guid("dc371f17-f2e0-48b1-8381-7ee6aca1320e"), Some(g));
        assert_eq!(parse_guid("not-a-guid"), None);
    }

    #[test]
    fn identifies_packaged_aumids() {
        assert!(is_packaged_aumid("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App", None));
        assert!(is_packaged_aumid("CustomId", Some("app:immersive")));
        assert!(!is_packaged_aumid("com.squirrel.Discord.Discord", Some("app:desktop")));
    }

    #[test]
    fn parses_self_closing_and_multiline_toast_tags() {
        assert_eq!(parse_toast_xml("<toast\n  launch='a=1&amp;b=2'\n  activationType='foreground'/>"), Some(ToastActivation::Foreground(Some("a=1&b=2".into()))));
        assert_eq!(
            parse_toast_xml("<toast launch=\"ms-settings:notifications\" activationType=\"protocol\"/>"),
            Some(ToastActivation::Protocol("ms-settings:notifications".into()))
        );
    }


    #[test]
    fn original_identity_rejects_replaced_or_reused_notification() {
        let expected = NotifItem { id: 73, aumid: "QA.App".into(), app: "QA".into(), title: "same".into(), body: "chat A".into(), at_ms: 1000 };
        assert!(matches_current(&expected, &expected));
        assert!(!matches_current(&expected, &NotifItem { body: "chat B".into(), ..expected.clone() }));
        assert!(!matches_current(&expected, &NotifItem { at_ms: 1001, ..expected.clone() }));
        assert!(!matches_current(&expected, &NotifItem { aumid: "Other.App".into(), ..expected.clone() }));
        assert!(!matches_current(&expected, &NotifItem { id: 74, ..expected.clone() }));
    }

    #[test]
    fn decodes_original_payload_without_replacing_unicode_identifiers() {
        let xml = "<toast launch='chat=日本語&amp;message=42'/>";
        assert_eq!(decode_toast_payload(xml.as_bytes()).as_deref(), Some(xml));
        let le: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = xml.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(decode_toast_payload(&le).as_deref(), Some(xml));
        assert_eq!(decode_toast_payload(&be).as_deref(), Some(xml));
        assert_eq!(decode_toast_payload(&[0xff, 0xfe, 0x01]), None);
        assert_eq!(decode_toast_payload(&[0xff, 0xff]), None);
    }

    #[test]
    fn only_body_activation_and_original_target_family_are_supported() {
        assert_eq!(parse_toast_xml("<toast activationType='background' launch='reply'/>"), None);
        assert_eq!(parse_toast_xml("<toast activationType='system' launch='dismiss'/>"), None);
        assert_eq!(parse_toast_xml("<toast activationType='protocol'/>"), None);
        assert_eq!(parse_toast_xml("<toast launch='a' launch='b'/>"), None);
        assert_eq!(parse_toast_xml("<toast activationType='protocol' launch='discord://-/channels/1/2' protocolActivationTargetApplicationPfn='App_123'/>"), Some(ToastActivation::TargetedProtocol { uri: "discord://-/channels/1/2".into(), package: "App_123".into() }));
        assert_eq!(parse_toast_xml("<toast launch='  opaque payload  '/>"), Some(ToastActivation::Foreground(Some("  opaque payload  ".into()))));
    }

    #[test]
    fn db_fixture_binds_exact_chat_even_when_title_and_id_collide() {
        let a = NotifItem { id: 42, aumid: "QA.Chat".into(), app: "QA Chat".into(), title: "Same title".into(), body: "日本語 & text".into(), at_ms: 10 };
        let b = NotifItem { at_ms: 11, body: "Other chat".into(), ..a.clone() };
        let xml = "<toast launch='chat=A&amp;message=日本語'><visual><binding template='ToastGeneric'><text>Same title</text><text>日本語 &amp; text</text></binding></visual></toast>";
        let xml_b = "<toast launch='chat=B'><visual><binding template='ToastGeneric'><text>Same title</text><text>Other chat</text></binding></visual></toast>";
        assert!(payload_matches(xml, &a));
        assert!(payload_matches(xml_b, &b));
        assert!(!payload_matches(xml, &b));
        assert!(!payload_matches("<toast launch='chat=A'/>", &a));
        let api = sqlite().unwrap();
        let p = std::env::temp_dir().join(format!("deskmate-notif-qa-{}-{}.db", std::process::id(), crate::time::now_unix_ms()));
        assert!(!p.exists());
        let c = CString::new(p.to_str().unwrap()).unwrap();
        let mut raw = std::ptr::null_mut();
        assert_eq!(unsafe { (api.open_v2)(c.as_ptr(), &mut raw, 2 | 4, std::ptr::null()) }, SQLITE_OK);
        let conn = DbGuard { api, db: raw };
        let exec = |sql: &str| {
            let mut s = std::ptr::null_mut();
            assert_eq!(unsafe { (api.prepare_v2)(conn.db, sql.as_ptr().cast(), sql.len() as c_int, &mut s, std::ptr::null_mut()) }, SQLITE_OK);
            let s = StmtGuard { api, stmt: s };
            assert_eq!(unsafe { (api.step)(s.stmt) }, 101);
        };
        exec("CREATE TABLE NotificationHandler(RecordId INTEGER,PrimaryId TEXT,HandlerType TEXT)");
        exec("CREATE TABLE Notification(Id INTEGER,HandlerId INTEGER,Type TEXT,Payload BLOB,ArrivalTime INTEGER)");
        exec("INSERT INTO NotificationHandler VALUES(1,'QA.Chat','app:desktop')");
        exec("INSERT INTO NotificationHandler VALUES(2,'Other.App','app:desktop')");
        let lit = |s: &str| format!("'{}'", s.replace('\'', "''"));
        exec(&format!("INSERT INTO Notification VALUES(42,1,'toast',{},116444736000100002)",lit(xml)));
        exec(&format!("INSERT INTO Notification VALUES(42,1,'toast',{},116444736000110005)",lit(xml_b)));
        exec(&format!("INSERT INTO Notification VALUES(42,2,'toast',{},116444736000100002)",lit(xml_b)));
        assert_eq!(parse_toast_xml(&query_toast_meta(&p,&a).unwrap().payload), Some(ToastActivation::Foreground(Some("chat=A&message=日本語".into()))));
        assert_eq!(parse_toast_xml(&query_toast_meta(&p,&b).unwrap().payload), Some(ToastActivation::Foreground(Some("chat=B".into()))));
        // Empty WinRT AUMID recovers the verified DB PrimaryId only when the row is unique and text matches.
        let empty_aumid_b = NotifItem { aumid: String::new(), ..b.clone() };
        assert_eq!(query_toast_meta(&p, &empty_aumid_b).map(|m| m.aumid), Some("QA.Chat".into()));
        assert!(query_toast_meta(&p,&NotifItem { body: "Other chat".into(), ..a.clone() }).is_none());
        assert!(query_toast_meta(&p,&NotifItem { at_ms: 12, ..a.clone() }).is_none());
        assert!(query_toast_meta(&p,&NotifItem { aumid: "Other.App".into(), ..a.clone() }).is_none());
        exec(&format!("INSERT INTO Notification VALUES(42,1,'toast',{},116444736000100003)",lit(xml)));
        assert!(query_toast_meta(&p,&a).is_none(), "ambiguous DB identity is refused");
        drop(conn);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn native_callback_receives_the_opaque_body_arguments_without_user_inputs() {
        use std::sync::{Arc, Mutex};
        use windows::core::implement;
        use windows::Win32::UI::Notifications::{INotificationActivationCallback_Impl, NOTIFICATION_USER_INPUT_DATA};
        #[implement(INotificationActivationCallback)]
        struct Callback { actual: Arc<Mutex<Vec<(String, String, u32)>>> }
        impl INotificationActivationCallback_Impl for Callback_Impl {
            fn Activate(&self, app: &PCWSTR, args: &PCWSTR, _data: *const NOTIFICATION_USER_INPUT_DATA, count: u32) -> windows::core::Result<()> {
                self.actual.lock().unwrap().push((unsafe { app.to_string()? }, unsafe { args.to_string()? }, count));
                Ok(())
            }
        }
        let actual = Arc::new(Mutex::new(Vec::new()));
        let cb: INotificationActivationCallback = Callback { actual: actual.clone() }.into();
        let payload = "action=click&chat=日本語%2F42&msg=17";
        assert!(dispatch_callback(&cb, "QA.Chat", payload));
        assert_eq!(*actual.lock().unwrap(), vec![("QA.Chat".into(), payload.into(), 0)]);
    }


    #[test]
    fn adaptive_group_subgroup_cdata_and_uppercase_hex_entities_match_generic_toast() {
        let xml = "<toast launch='thread=99'><visual><binding template='ToastGeneric'><text>Team Chat</text><group><subgroup><text><![CDATA[Alice & Bob <3]]></text><text>Build &#X2713; ready</text></subgroup></group></binding></visual></toast>";
        let expected = NotifItem {
            id: 9,
            aumid: "QA.Teams".into(),
            app: "Teams".into(),
            title: "Team Chat".into(),
            body: "Alice & Bob <3\nBuild \u{2713} ready".into(),
            at_ms: 5000,
        };
        assert!(payload_matches(xml, &expected));
        // Classic templates do not support adaptive group/subgroup nesting.
        let classic = xml.replace("ToastGeneric", "ToastText04");
        assert!(!payload_matches(&classic, &expected));
        // DOCTYPE and unclosed CDATA remain refused.
        assert!(!payload_matches("<!DOCTYPE toast><toast><visual><binding template='ToastGeneric'><text>Hi</text></binding></visual></toast>", &expected));
        assert!(!payload_matches("<toast><visual><binding template='ToastGeneric'><text><![CDATA[unclosed</text></binding></visual></toast>", &expected));
    }

    #[test]
    fn system_toast_destinations_map_official_windows_senders_for_win10_and_win11() {
        for is_win11 in [false, true] {
            assert_eq!(
                system_toast_destination("Windows.Defender.SecurityCenter", is_win11),
                Some(SystemToastTarget::PackageUri { uri: "windowsdefender://", package: SECURITY_PACKAGE })
            );
            assert_eq!(
                system_toast_destination("Windows.Defender", is_win11),
                Some(SystemToastTarget::PackageUri { uri: "windowsdefender://", package: SECURITY_PACKAGE })
            );
            assert_eq!(
                system_toast_destination("Windows.SystemToast.SecurityCenter", is_win11),
                Some(SystemToastTarget::PackageUri { uri: "windowsdefender://", package: SECURITY_PACKAGE })
            );
            assert_eq!(system_toast_destination("Windows.SystemToast.WindowsUpdate.MoNotification", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:windowsupdate")));
            assert_eq!(system_toast_destination("Windows.SystemToast.Bluetooth", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:bluetooth")));
            assert_eq!(system_toast_destination("Windows.SystemToast.Bthprops", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:bluetooth")));
            assert_eq!(system_toast_destination("Windows.SystemToast.StorSvc", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:storagesense")));
            assert_eq!(system_toast_destination("Windows.SystemToast.StartupApp", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:startupapps")));
            assert_eq!(system_toast_destination("Windows.SystemToast.WiFiNetworkManager", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:network-wifi")));
            assert_eq!(system_toast_destination("Windows.SystemToast.Usb.Notification", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:connecteddevices")));
            assert_eq!(system_toast_destination("Windows.SystemToast.DeviceManagement", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:workplace")));
            assert_eq!(system_toast_destination("Windows.SystemToast.DefaultAudioEndpoint", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:sound")));
            assert_eq!(system_toast_destination("Windows.System.Audio", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:sound")));
            assert_eq!(system_toast_destination("Windows.SystemToast.Explorer", is_win11), Some(SystemToastTarget::Explorer));
            assert_eq!(system_toast_destination("Windows.SystemToast.AccountHealth", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:accounts")));
            assert_eq!(system_toast_destination("Windows.SystemToast.TimeZoneChange", is_win11), Some(SystemToastTarget::SettingsUri("ms-settings:dateandtime")));
            assert_eq!(system_toast_destination("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App", is_win11), None);
            assert_eq!(system_toast_destination("Deskmate.QA.Nonexistent", is_win11), None);
        }
        assert_eq!(
            system_toast_destination("Microsoft.Windows.DynamicLightingToastHandler", true),
            Some(SystemToastTarget::SettingsUri("ms-settings:personalization-lighting"))
        );
        assert_eq!(
            system_toast_destination("Microsoft.Windows.DynamicLightingToastHandler", false),
            Some(SystemToastTarget::SettingsUri("ms-settings:personalization"))
        );
    }

    #[test]
    fn icon_uri_and_local_server_parsers_extract_only_verified_exe_paths() {
        assert_eq!(parse_exe_from_icon_uri(r"C:\Program Files\App\app.exe"), Some(r"C:\Program Files\App\app.exe"));
        assert_eq!(parse_exe_from_icon_uri(r#""C:\Tools\demo.exe,0""#), Some(r"C:\Tools\demo.exe"));
        assert_eq!(parse_exe_from_icon_uri(r"C:\Tools\demo.exe,-101"), Some(r"C:\Tools\demo.exe"));
        assert_eq!(parse_exe_from_icon_uri(r"C:\Tools\icon.png"), None);
        assert_eq!(parse_exe_from_icon_uri(r"relative\app.exe"), None);
        assert_eq!(parse_exe_from_icon_uri("C:\\Tools\\bad\n.exe"), None);

        assert_eq!(parse_local_server_exe(r#""C:\Program Files\Browser\app.exe" -ToastActivated"#), Some(r"C:\Program Files\Browser\app.exe"));
        assert_eq!(parse_local_server_exe(r"C:\Tools\chat.exe --bg"), Some(r"C:\Tools\chat.exe"));
        assert_eq!(parse_local_server_exe(r"relative\chat.exe"), None);
        assert!(is_headless_helper_exe(r"C:\Program Files\Google\Chrome\Application\130\notification_helper.exe"));
        assert!(!is_headless_helper_exe(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));

        assert_eq!(base_aumid_prefix("Chrome.UserData.Profile1"), Some("Chrome"));
        assert_eq!(base_aumid_prefix("MSEdge.ABCDEF1234"), Some("MSEdge"));
        assert_eq!(base_aumid_prefix("Vendor.App_abc!App"), None);
        assert_eq!(base_aumid_prefix(r"C:\Tools\app.exe"), None);
    }

    #[test]
    fn live_state_distinguishes_exact_expired_and_reused_or_denied() {
        let expected = NotifItem { id: 12, aumid: "QA.App".into(), app: "QA".into(), title: "Hi".into(), body: "Body".into(), at_ms: 500 };
        let replaced = NotifItem { body: "Different".into(), ..expected.clone() };
        let empty_sender = NotifItem { aumid: String::new(), app: String::new(), ..expected.clone() };
        let empty_aumid_with_app = NotifItem { aumid: String::new(), app: "QA".into(), ..expected.clone() };
        assert_eq!(classify_live_state(true, &expected, Some(&expected)), LiveState::Exact);
        assert_eq!(classify_live_state(true, &expected, None), LiveState::Expired);
        assert_eq!(classify_live_state(true, &expected, Some(&replaced)), LiveState::Blocked);
        assert_eq!(classify_live_state(false, &expected, Some(&expected)), LiveState::Blocked);
        assert_eq!(classify_live_state(false, &expected, None), LiveState::Blocked);
        assert_eq!(classify_live_state(true, &empty_sender, None), LiveState::Blocked);
        assert_eq!(classify_live_state(true, &empty_aumid_with_app, Some(&empty_aumid_with_app)), LiveState::Exact);
        assert_eq!(classify_live_state(true, &empty_aumid_with_app, None), LiveState::Expired);
    }

    #[test]
    fn unsupported_notification_is_reported_without_a_panel_fallback() {
        use windows::Win32::Foundation::HWND;
        let (tx,rx)=EventSender::new(HWND::default());
        let impossible=NotifItem{id:u32::MAX,at_ms:1,aumid:"Deskmate.QA.Nonexistent".into(),app:"QA".into(),title:"synthetic".into(),body:String::new()};
        open(impossible,tx);
        assert!(matches!(rx.recv_timeout(Duration::from_secs(4)),Ok(AppEvent::NotificationOpenUnavailable)));
    }
}