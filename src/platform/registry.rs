//! User-hive and machine-hive Windows registry reads and writes, handling
//! Microsoft Store's registry virtualization via System32's `reg.exe` in one place.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegDeleteKeyValueW, RegDeleteKeyW, RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::{HSTRING, PCWSTR, PWSTR};

use super::process::{is_current_elevated, launch_elevated_system_tool_wait, quote_windows_arg, system32};
use crate::store::STORE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    Hkcu,
    Hklm,
}

impl Hive {
    fn root(self) -> HKEY {
        match self {
            Hive::Hkcu => HKEY_CURRENT_USER,
            Hive::Hklm => HKEY_LOCAL_MACHINE,
        }
    }
}

struct KeyGuard(HKEY);
impl Drop for KeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// A DWORD value under HKCU, or `None` when absent.
pub fn read_number(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut v = 0u32;
    let mut len = 4u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut len)) };
    (r == ERROR_SUCCESS).then_some(v)
}

/// A DWORD value from `hive\key\name`.
pub fn read_dword(hive: Hive, key: &str, name: &str) -> Option<u32> {
    let k = HSTRING::from(key);
    let n = HSTRING::from(name);
    let mut v = 0u32;
    let mut len = 4u32;
    let r = unsafe { RegGetValueW(hive.root(), &k, &n, RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut len)) };
    (r == ERROR_SUCCESS).then_some(v)
}

/// A string (`REG_SZ` or expanded `REG_EXPAND_SZ`) value from `hive\key\name`.
pub fn read_string(hive: Hive, key: &str, name: &str) -> Option<String> {
    let k = HSTRING::from(key);
    let n = HSTRING::from(name);
    let mut len = 0u32;
    let r = unsafe { RegGetValueW(hive.root(), &k, &n, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, None, Some(&mut len)) };
    if r != ERROR_SUCCESS || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
    let r = unsafe { RegGetValueW(hive.root(), &k, &n, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    if r != ERROR_SUCCESS {
        return None;
    }
    let chars = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(buf[..chars].split(|&c| c == 0).next()?);
    (!s.is_empty()).then_some(s)
}

/// A binary (`REG_BINARY`) value from `hive\key\name`.
pub fn read_bytes(hive: Hive, key: &str, name: &str) -> Option<Vec<u8>> {
    let k = HSTRING::from(key);
    let n = HSTRING::from(name);
    let mut len = 0u32;
    let r = unsafe { RegGetValueW(hive.root(), &k, &n, RRF_RT_REG_BINARY, None, None, Some(&mut len)) };
    if r != ERROR_SUCCESS || len == 0 || len > 4096 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let r = unsafe { RegGetValueW(hive.root(), &k, &n, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut len)) };
    if r != ERROR_SUCCESS {
        return None;
    }
    buf.truncate(len as usize);
    Some(buf)
}

/// Enumerates all `REG_SZ` and `REG_EXPAND_SZ` values in `hive\key`, expanding `%ENV%` references.
pub fn enum_string_values(hive: Hive, key: &str) -> Vec<(String, String)> {
    let k = HSTRING::from(key);
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(hive.root(), &k, None, KEY_READ, &mut hkey) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let guard = KeyGuard(hkey);
    let mut out = Vec::new();
    let mut idx = 0u32;
    let mut name_buf = vec![0u16; 512];
    let mut data_buf = vec![0u8; 4096];
    loop {
        let mut name_len = name_buf.len() as u32;
        let mut data_len = data_buf.len() as u32;
        let mut kind = 0u32;
        let st = unsafe {
            RegEnumValueW(
                guard.0,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut kind),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if st == ERROR_NO_MORE_ITEMS {
            break;
        }
        idx = idx.saturating_add(1);
        if st != ERROR_SUCCESS {
            continue;
        }
        if kind != REG_SZ.0 && kind != REG_EXPAND_SZ.0 {
            continue;
        }
        let name = String::from_utf16_lossy(&name_buf[..(name_len as usize).min(name_buf.len())]);
        let wide_len = (data_len as usize / 2).min(data_buf.len() / 2);
        let wide: Vec<u16> = data_buf[..wide_len * 2].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let raw = String::from_utf16_lossy(wide.split(|&c| c == 0).next().unwrap_or(&[]));
        let val = if kind == REG_EXPAND_SZ.0 { expand_env(&raw) } else { raw };
        if !name.is_empty() && !val.is_empty() {
            out.push((name, val));
        }
    }
    out
}

/// Enumerates immediate subkey names under `hive\key`.
pub fn enum_subkeys(hive: Hive, key: &str) -> Vec<String> {
    let k = HSTRING::from(key);
    let mut hkey = HKEY::default();
    if unsafe { RegOpenKeyExW(hive.root(), &k, None, KEY_READ, &mut hkey) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let guard = KeyGuard(hkey);
    let mut out = Vec::new();
    let mut idx = 0u32;
    let mut buf = vec![0u16; 512];
    loop {
        let mut len = buf.len() as u32;
        let st = unsafe { RegEnumKeyExW(guard.0, idx, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None) };
        if st == ERROR_NO_MORE_ITEMS {
            break;
        }
        idx = idx.saturating_add(1);
        if st == ERROR_SUCCESS && len > 0 {
            out.push(String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]));
        }
    }
    out
}

fn expand_env(input: &str) -> String {
    expand_env_with(input, |name| std::env::var(name).ok())
}

fn expand_env_with(input: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            out.push('%');
            out.push_str(after);
            return out;
        };
        let name = &after[..end];
        if name.is_empty() {
            out.push('%');
        } else if let Some(val) = lookup(name) {
            out.push_str(&val);
        } else {
            out.push('%');
            out.push_str(name);
            out.push('%');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

pub fn write_number(key: PCWSTR, name: PCWSTR, v: u32) -> Result<(), String> {
    write(key, name, REG_DWORD, &v.to_le_bytes())
}

pub fn write_bytes(key: PCWSTR, name: PCWSTR, v: &[u8]) -> Result<(), String> {
    write(key, name, REG_BINARY, v)
}

pub fn write_hkcu_number(key: &str, name: &str, v: u32) -> Result<(), String> {
    let k = HSTRING::from(key);
    let n = HSTRING::from(name);
    write_number(PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), v)
}

pub fn write_hkcu_bytes(key: &str, name: &str, v: &[u8]) -> Result<(), String> {
    let k = HSTRING::from(key);
    let n = HSTRING::from(name);
    write_bytes(PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), v)
}

/// Writes a `REG_SZ` string value under HKLM (caller must already be elevated).
pub fn write_hklm_string(key: &str, name: &str, value: &str) -> Result<(), String> {
    let k = HSTRING::from(key);
    let n = HSTRING::from(name);
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let r = unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, &k, &n, REG_SZ.0, Some(wide.as_ptr().cast()), size_of_val(&wide[..]) as u32) };
    r.ok().map_err(|e| e.message())
}

/// Deletes a single value under HKLM (caller must already be elevated).
/// Missing key or value is treated as `Ok(())`.
pub fn delete_hklm_value(key: &str, name: &str) -> Result<(), String> {
    let k = HSTRING::from(key);
    let n = HSTRING::from(name);
    let r = unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, &k, &n) };
    if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        r.ok().map_err(|e| e.message())
    }
}

/// Deletes an HKLM subkey only if Windows considers it empty.
pub fn delete_hklm_key_if_empty(key: &str) {
    let k = HSTRING::from(key);
    unsafe {
        let _ = RegDeleteKeyW(HKEY_LOCAL_MACHINE, &k);
    }
}

fn hklm_reg_binary_args(key: &str, name: &str, v: &[u8]) -> Result<String, String> {
    if key.is_empty() || name.is_empty() || key.chars().any(char::is_control) || name.chars().any(char::is_control) {
        return Err(k!("Windows refused the change").into());
    }
    let full_key = format!(r"HKLM\{key}");
    Ok(format!("add {} /v {} /t REG_BINARY /d {} /f", quote_windows_arg(&full_key), quote_windows_arg(name), crate::hex::encode(v)))
}

/// Writes `REG_BINARY` under HKLM, elevating System32 `reg.exe` when needed,
/// and waits to verify that the requested bytes were actually written.
pub fn write_hklm_bytes_elevated(key: &str, name: &str, v: &[u8]) -> Result<(), String> {
    if !STORE && is_current_elevated() {
        let k = HSTRING::from(key);
        let n = HSTRING::from(name);
        let r = unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, &k, &n, REG_BINARY.0, Some(v.as_ptr().cast()), v.len() as u32) };
        return r.ok().map_err(|e| e.message());
    }
    let args = hklm_reg_binary_args(key, name, v)?;
    launch_elevated_system_tool_wait("reg.exe", &args)?;
    if read_bytes(Hive::Hklm, key, name).as_deref() == Some(v) {
        Ok(())
    } else {
        Err(k!("Windows refused the change").into())
    }
}

/// Packaged Store apps virtualize direct registry writes; `reg.exe` writes to
/// the real HKCU hive that Windows reads.
fn write(key: PCWSTR, name: PCWSTR, kind: REG_VALUE_TYPE, v: &[u8]) -> Result<(), String> {
    if !STORE {
        let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key, name, kind.0, Some(v.as_ptr().cast()), v.len() as u32) };
        return r.ok().map_err(|e| e.message());
    }
    by_reg_exe(key, name, kind, v)
}

fn by_reg_exe(key: PCWSTR, name: PCWSTR, kind: REG_VALUE_TYPE, v: &[u8]) -> Result<(), String> {
    let exe = system32("reg.exe").ok_or(k!("Windows' folder wasn't found"))?;
    let text = |s: PCWSTR| unsafe { s.to_string() }.map_err(|e| e.to_string());
    let (kind, data) = as_text(kind, v);
    let done = Command::new(exe)
        .args(["add", &format!(r"HKCU\{}", text(key)?), "/v", &text(name)?, "/t", kind, "/d", &data, "/f"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .status()
        .map_err(|e| e.to_string())?;
    if done.success() { Ok(()) } else { Err(k!("Windows refused the change").into()) }
}

/// Format a value for `reg.exe add /t <kind> /d <data>`.
fn as_text(kind: REG_VALUE_TYPE, v: &[u8]) -> (&'static str, String) {
    match <[u8; 4]>::try_from(v) {
        Ok(n) if kind == REG_DWORD => ("REG_DWORD", u32::from_le_bytes(n).to_string()),
        _ => ("REG_BINARY", crate::hex::encode(v)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{RRF_RT_ANY, RegDeleteTreeW, RegGetValueW};
    use windows::core::w;

    #[test]
    fn both_ways_write_the_same() {
        let key = w!(r"Software\Deskmate test $a.b");
        let read = |name| {
            let (mut buf, mut len, mut kind) = ([0u8; 64], 64u32, REG_VALUE_TYPE(0));
            unsafe { RegGetValueW(HKEY_CURRENT_USER, key, name, RRF_RT_ANY, Some(&mut kind), Some(buf.as_mut_ptr().cast()), Some(&mut len)) }.ok().unwrap();
            (kind, buf[..len as usize].to_vec())
        };
        for (kind, v) in [(REG_DWORD, vec![1, 0, 0, 0]), (REG_DWORD, vec![0, 0, 0, 0x80]), (REG_BINARY, vec![0x43, 0, 0xFF, 1]), (REG_BINARY, vec![7; 43])] {
            by_reg_exe(key, w!("new way"), kind, &v).unwrap();
            assert_eq!(read(w!("new way")), (kind, v.clone()));
            write(key, w!("usual way"), kind, &v).unwrap();
            assert_eq!(read(w!("usual way")), (kind, v));
        }
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key) }.ok().unwrap();
    }

    #[test]
    fn read_string_reads_cpu_name_from_hklm() {
        let cpu = read_string(Hive::Hklm, r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString");
        assert!(cpu.is_some_and(|s| !s.trim().is_empty()));
    }

    #[test]
    fn expand_env_expands_known_vars_and_preserves_unknown() {
        let r = expand_env_with(r"%WINDIR%\system32\%NO_SUCH%\app.exe", |k| (k == "WINDIR").then(|| r"C:\Windows".to_string()));
        assert_eq!(r, r"C:\Windows\system32\%NO_SUCH%\app.exe");
        assert_eq!(expand_env_with("plain.exe", |_| None), "plain.exe");
    }

    #[test]
    fn hklm_reg_binary_args_quotes_safely_and_rejects_control_chars() {
        let ok = hklm_reg_binary_args(r"Software\Test Key", r#"App "Name"\"#, &[0x02, 0x0A]).unwrap();
        assert_eq!(ok, r#"add "HKLM\Software\Test Key" /v "App \"Name\"\\" /t REG_BINARY /d 020a /f"#);
        assert!(hklm_reg_binary_args(r"Software\Test", "bad\nname", &[0x02]).is_err());
        assert!(hklm_reg_binary_args(r"Software\Test", "bad\0name", &[0x02]).is_err());
        assert!(hklm_reg_binary_args("", "name", &[0x02]).is_err());
        assert!(hklm_reg_binary_args(r"Software\Test", "", &[0x02]).is_err());
    }
}
