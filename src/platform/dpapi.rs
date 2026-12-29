//! Windows DPAPI per-user encryption for sealed settings, clipboard secrets,
//! calendar feed links, and Store-protected user files.

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};

const PREFIX: &str = "dpapi:";

fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 }
}

fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as *mut _)));
        v
    }
}

/// Encrypts `bytes` for the current Windows user (`on`), or decrypts them
/// again; `None` if Windows refuses.
pub fn protect(bytes: &[u8], on: bool) -> Option<Vec<u8>> {
    let input = blob(bytes);
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if on {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    }
    .ok()?;
    Some(take(out))
}

/// `text`, encrypted for the current Windows user, as hex-encoded text.
pub fn seal(text: &str) -> Option<String> {
    let bytes = protect(text.as_bytes(), true)?;
    Some(format!("{PREFIX}{}", crate::hex::encode(&bytes)))
}

/// Decrypts what `seal` produced; `None` for anything else or another user's data.
pub fn unseal(sealed: &str) -> Option<String> {
    let bytes = crate::hex::decode(sealed.strip_prefix(PREFIX)?)?;
    String::from_utf8(protect(&bytes, false)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_round_trips_and_hides_the_text() {
        let s = seal("hunter2").unwrap();
        assert!(s.starts_with(PREFIX));
        assert!(!s.contains("hunter2"));
        assert_eq!(unseal(&s).as_deref(), Some("hunter2"));
    }

    #[test]
    fn unseal_rejects_tampered_or_plain_text() {
        assert_eq!(unseal("hunter2"), None);
        assert_eq!(unseal("dpapi:zz"), None);
        assert_eq!(unseal("dpapi:a\u{e9}b"), None);
        let mut s = seal("x").unwrap();
        let tail = if s.ends_with("00") { "ff" } else { "00" };
        s.replace_range(s.len() - 2.., tail);
        assert_eq!(unseal(&s), None);
    }
}
