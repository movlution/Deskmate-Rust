//! Small files in the data folder, written whole or not at all.

use std::io;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::clipboard::secret::protect;
use crate::log;
use crate::store::STORE;

/// In front of a file that only this Windows account can read.
const SEALED: &[u8] = b"sealed:";

/// Writes `file` whole or not at all. The Store asks for encryption, so its
/// copy seals everything for this Windows account.
pub fn write(file: &Path, bytes: Vec<u8>) -> io::Result<()> {
    let bytes = if STORE { sealed(&bytes).ok_or_else(|| io::Error::other("not encrypted"))? } else { bytes };
    let mut new = file.as_os_str().to_owned();
    new.push(".tmp");
    std::fs::write(&new, bytes)?;
    std::fs::rename(&new, file)
}

/// What `write` wrote, sealed or not.
pub fn read(file: &Path) -> io::Result<Vec<u8>> {
    unseal(std::fs::read(file)?)
}

fn unseal(bytes: Vec<u8>) -> io::Result<Vec<u8>> {
    match bytes.strip_prefix(SEALED) {
        Some(s) => protect(s, false).ok_or_else(|| io::Error::other("another account's")),
        None => Ok(bytes),
    }
}

fn sealed(bytes: &[u8]) -> Option<Vec<u8>> {
    Some([SEALED, &protect(bytes, true)?].concat())
}

/// What is in `file`; the default when there is none. One that can't be
/// understood is put aside as ".bad", not written over.
pub fn load<T: DeserializeOwned + Default>(file: &Path) -> T {
    let bytes = match read(file) {
        Ok(b) => b,
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                log::debug(&format!("reading {} failed: {e}", file.display()));
                let _ = std::fs::copy(file, file.with_extension("bad"));
            }
            return T::default();
        }
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        log::debug(&format!("{} is damaged: {e}", file.display()));
        let _ = std::fs::rename(file, file.with_extension("bad"));
        T::default()
    })
}

pub fn save<T: Serialize>(file: &Path, v: &T) -> io::Result<()> {
    write(file, serde_json::to_vec(v)?)
}

/// The exact file this editing session read, or its confirmed absence.
pub enum Snapshot {
    Missing,
    Loaded(Vec<u8>),
}

/// Exact byte match, including EOF. Read at most the snapshot plus one byte,
/// even if another program has replaced the original with a much larger file.
fn same_snapshot(reader: impl io::Read, expected: &[u8]) -> io::Result<bool> {
    use io::Read;
    let mut bytes = Vec::new();
    reader.take(expected.len().saturating_add(1) as u64).read_to_end(&mut bytes)?;
    Ok(bytes == expected)
}

impl Snapshot {
    /// A failed read, decrypt, or parse is different from a missing file.
    /// Never move, delete, or replace its original bytes on a read failure.
    pub fn load<T: DeserializeOwned + Default>(file: &Path) -> io::Result<(Self, T)> {
        let raw = match std::fs::read(file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Self::Missing, T::default())),
            Err(e) => return Err(e),
        };
        Self::decode(raw)
    }

    /// The Todo panel bounds a possibly damaged input before parsing or decryption.
    pub fn load_bounded<T: DeserializeOwned + Default>(file: &Path, max_bytes: u64) -> io::Result<(Self, T)> {
        use std::io::Read;
        let handle = match std::fs::File::open(file) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((Self::Missing, T::default())),
            Err(e) => return Err(e),
        };
        let mut raw = Vec::new();
        handle.take(max_bytes.saturating_add(1)).read_to_end(&mut raw)?;
        if raw.len() as u64 > max_bytes {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "task list is too large"));
        }
        Self::decode(raw)
    }

    fn decode<T: DeserializeOwned>(raw: Vec<u8>) -> io::Result<(Self, T)> {
        let decoded = if let Some(s) = raw.strip_prefix(SEALED) {
            let plain = protect(s, false).ok_or_else(|| io::Error::other("another account's"))?;
            serde_json::from_slice(&plain)?
        } else {
            serde_json::from_slice(&raw)?
        };
        Ok((Self::Loaded(raw), decoded))
    }

    /// Save to a unique sibling first, flush its contents, then publish it in
    /// one rename. If no file was read, publishing must not replace anything.
    /// For a loaded file the comparison happens immediately before publish.
    /// Windows does not offer a compare-and-replace rename here, so arbitrary
    /// writers do not share the editing session's serialization.
    pub fn save<T: Serialize>(&mut self, file: &Path, value: &T) -> Result<(), GuardedSaveError> {
        self.save_inner(file, value, STORE)
    }

    /// Recovery may use an alternate folder; never place a plain draft there.
    pub fn save_protected<T: Serialize>(&mut self, file: &Path, value: &T) -> Result<(), GuardedSaveError> {
        self.save_inner(file, value, true)
    }

    fn save_inner<T: Serialize>(&mut self, file: &Path, value: &T, protected: bool) -> Result<(), GuardedSaveError> {
        use std::fs::OpenOptions;
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW};
        use windows::core::HSTRING;

        let bytes = serde_json::to_vec(value).map_err(io::Error::from)?;
        let bytes = if protected { sealed(&bytes).ok_or_else(|| io::Error::other("not encrypted"))? } else { bytes };
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let mut name = file.as_os_str().to_owned();
        name.push(format!(".{}.{}.tmp", std::process::id(), SERIAL.fetch_add(1, Ordering::Relaxed)));
        let temp = std::path::PathBuf::from(name);
        let mut staged = OpenOptions::new().write(true).create_new(true).open(&temp)?;
        let prepared = staged.write_all(&bytes).and_then(|_| staged.sync_all());
        drop(staged);

        let attempt = || {
            prepared?;
            let flags = match self {
                Self::Missing => MOVEFILE_WRITE_THROUGH,
                Self::Loaded(expected) => match std::fs::File::open(file).and_then(|reader| same_snapshot(reader, expected)) {
                    Ok(true) => MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING,
                    Ok(_) => return Err(GuardedSaveError::Changed),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(GuardedSaveError::Changed),
                    Err(e) => return Err(e.into()),
                },
            };
            match unsafe { MoveFileExW(&HSTRING::from(temp.as_path()), &HSTRING::from(file), flags) }.map_err(io::Error::from) {
                Ok(()) => Ok(()),
                Err(e) if matches!(self, Self::Missing) && e.kind() == io::ErrorKind::AlreadyExists => Err(GuardedSaveError::Changed),
                Err(e) => Err(e.into()),
            }
        };
        if let Err(e) = attempt() {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        *self = Self::Loaded(bytes);
        Ok(())
    }
}

#[derive(Debug)]
pub enum GuardedSaveError {
    Changed,
    Io(io::Error),
}

impl From<io::Error> for GuardedSaveError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
#[cfg(test)]
pub fn test_file(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("deskmate-{name}-{}.json", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_compare_reads_at_most_one_byte_past_the_original() {
        let mut big = io::Cursor::new(vec![b'x'; 600 * 1024]);
        assert!(!same_snapshot(&mut big, b"xxx").unwrap());
        assert_eq!(big.position(), 4);
        assert!(same_snapshot(&b"xxx"[..], b"xxx").unwrap());
        assert!(!same_snapshot(&b"xx"[..], b"xxx").unwrap());
        assert!(!same_snapshot(&b"xyx"[..], b"xxx").unwrap());
    }

    #[test]
    fn a_large_external_replacement_is_preserved_and_an_unchanged_file_can_save() {
        let file = test_file("guarded-todo-large-external");
        let first = b"[1]";
        std::fs::write(&file, first).unwrap();
        let (mut snap, _) = Snapshot::load_bounded::<Vec<u32>>(&file, 512 * 1024).unwrap();
        let big = vec![b'z'; 600 * 1024];
        std::fs::write(&file, &big).unwrap();
        assert!(matches!(snap.save_protected(&file, &vec![2u32]), Err(GuardedSaveError::Changed)));
        assert_eq!(std::fs::read(&file).unwrap(), big);
        std::fs::write(&file, first).unwrap();
        snap.save_protected(&file, &vec![2u32]).unwrap();
        assert!(std::fs::read(&file).unwrap().starts_with(SEALED));
        let (_, saved) = Snapshot::load_bounded::<Vec<u32>>(&file, 512 * 1024).unwrap();
        assert_eq!(saved, [2u32]);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn a_sealed_file_reads_as_it_was() {
        let file = test_file("sealed");
        std::fs::write(&file, sealed(br#"["secret"]"#).unwrap()).unwrap();
        assert!(!String::from_utf8_lossy(&std::fs::read(&file).unwrap()).contains("secret"));
        assert_eq!(load::<Vec<String>>(&file), ["secret"]);
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn what_is_saved_comes_back_and_a_damaged_file_is_kept() {
        let file = test_file("kept");
        assert_eq!(load::<Vec<String>>(&file), Vec::<String>::new());
        save(&file, &["চা", "b"]).unwrap();
        assert_eq!(load::<Vec<String>>(&file), ["চা", "b"]);
        std::fs::write(&file, "[\"cut o").unwrap();
        assert_eq!(load::<Vec<String>>(&file), Vec::<String>::new());
        let bad = file.with_extension("bad");
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), "[\"cut o");
        std::fs::remove_file(&bad).unwrap();
    }
}
