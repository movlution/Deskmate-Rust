//! Local, private sidecars for Notes image references. No clipboard or renderer.
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf, Prefix};

use windows::Win32::Foundation::{GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::CoCreateGuid;
use windows::core::HSTRING;

use super::media_input::ImagePayload;
use crate::clipboard::secret::protect;

pub(crate) const MAX_PNG_BYTES: usize = 12 * 1024 * 1024;
pub(crate) const MAX_EDGE: u32 = 4096;
pub(crate) const MAX_PIXELS: u64 = 8_000_000;
const MAX_ENTRIES: usize = 128;
const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_STORED_BYTES: usize = MAX_PNG_BYTES + 64 * 1024;
// GetDriveTypeW return values from winbase.h.
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const FOLDER: &str = "notes-images-v1";
const LOCK_FILE: &str = ".writer-lock";
const MAGIC: &[u8] = b"Deskmate-note-png-v1\0";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct AttachmentId([u8; 16]);

impl AttachmentId {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        if s.len() != 32 || !s.bytes().all(|x| x.is_ascii_digit() || (b'a'..=b'f').contains(&x)) {
            return None;
        }
        Some(Self(crate::hex::decode(s)?.try_into().ok()?))
    }

    fn new() -> Result<Self, AttachmentError> {
        let guid = unsafe { CoCreateGuid() }.map_err(|_| AttachmentError::Unavailable)?;
        Ok(Self(guid.to_u128().to_be_bytes()))
    }

    fn filename(self) -> String {
        format!("{self}.png.sealed")
    }
}

impl fmt::Display for AttachmentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AttachmentError {
    ClipboardChanged,
    InvalidImage,
    TooLarge,
    Full,
    Unavailable,
    Missing,
}

#[derive(Clone)]
pub(crate) struct ImageStore {
    root: PathBuf,
}

impl ImageStore {
    /// The caller supplies the already established, app-owned Notes file.
    /// This derives one fixed sibling. It never accepts clipboard/note paths or
    /// accesses the filesystem (the subsequent work belongs on workers).
    pub(crate) fn for_notes_file(file: &Path) -> Result<Self, AttachmentError> {
        let parent = file.parent().ok_or(AttachmentError::Unavailable)?;
        let mut parts = file.components();
        if !matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || parts.next() != Some(Component::RootDir)
            || !parts.all(|p| matches!(p, Component::Normal(x) if !x.to_string_lossy().contains(':')))
            || file.file_name().is_none()
        {
            return Err(AttachmentError::Unavailable);
        }
        Ok(Self { root: parent.join(FOLDER) })
    }

    pub(super) fn commit(&self, image: ImagePayload) -> Result<AttachmentId, AttachmentError> {
        let actual = png_size(&image.data)?;
        if actual != (image.width, image.height) {
            return Err(AttachmentError::InvalidImage);
        }
        let id = AttachmentId::new()?;
        let locked = pin_chain(&self.root, true)?;
        let path = self.root.join(LOCK_FILE);
        // Nonblocking cross-process writer exclusion for quota and publish.
        let _writer = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .map_err(|_| AttachmentError::Unavailable)?;
        ordinary(&_writer, false)?;

        // Bind authenticated bytes to the exact ID. File names are not a
        // cryptographic identity. Both app editions protect sidecars at rest.
        let mut plain = Vec::with_capacity(id.0.len() + image.data.len());
        plain.extend_from_slice(&id.0);
        plain.extend_from_slice(&image.data);
        let encrypted = protect(&plain, true).ok_or(AttachmentError::Unavailable)?;
        if MAGIC.len() + encrypted.len() > MAX_STORED_BYTES {
            return Err(AttachmentError::TooLarge);
        }
        ensure_quota(&self.root, MAGIC.len() + encrypted.len(), MAX_ENTRIES, MAX_TOTAL_BYTES)?;

        let stage = self.root.join(format!("{id}.stage"));
        let path = self.root.join(id.filename());
        // DELETE access is used only for this handle's own publish or discard.
        // Unique creates never replace an existing staging/final file.
        let mut owned = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_WRITE_THROUGH.0)
            .access_mode(GENERIC_WRITE.0 | DELETE.0)
            .open(stage)
            .map_err(|_| AttachmentError::Unavailable)?;
        let attempt = || -> io::Result<()> {
            owned.write_all(MAGIC)?;
            owned.write_all(&encrypted)?;
            owned.sync_all()?;
            publish(&owned, &path)?;
            owned.sync_all()
        }();
        if attempt.is_err() {
            discard(&owned);
            return Err(AttachmentError::Unavailable);
        }
        drop(owned);
        drop(locked);
        Ok(id)
    }

    /// Worker only. No path is exposed to the renderer or included in the token.
    pub(super) fn load(&self, id: AttachmentId) -> Result<ImagePayload, AttachmentError> {
        let locked = pin_chain(&self.root, false)?;
        let file =
            OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(self.root.join(id.filename())).map_err(read_error)?;
        let len = ordinary(&file, false)?.len();
        if len > MAX_STORED_BYTES as u64 {
            return Err(AttachmentError::TooLarge);
        }
        let mut sealed = Vec::with_capacity(len as usize);
        file.take(MAX_STORED_BYTES as u64 + 1).read_to_end(&mut sealed).map_err(read_error)?;
        if sealed.len() > MAX_STORED_BYTES {
            return Err(AttachmentError::TooLarge);
        }
        let plain = protect(sealed.strip_prefix(MAGIC).ok_or(AttachmentError::InvalidImage)?, false).ok_or(AttachmentError::InvalidImage)?;
        let bytes = plain.strip_prefix(id.0.as_slice()).ok_or(AttachmentError::InvalidImage)?;
        let (width, height) = png_size(bytes)?;
        drop(locked);
        Ok(ImagePayload { data: bytes.to_vec(), width, height })
    }
}

fn read_error(e: io::Error) -> AttachmentError {
    if e.kind() == io::ErrorKind::NotFound { AttachmentError::Missing } else { AttachmentError::Unavailable }
}

fn handle(file: &File) -> HANDLE {
    HANDLE(file.as_raw_handle())
}

fn ordinary(file: &File, directory: bool) -> Result<fs::Metadata, AttachmentError> {
    let m = file.metadata().map_err(read_error)?;
    if (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 || m.is_dir() != directory || (!directory && !m.is_file()) {
        return Err(AttachmentError::Unavailable);
    }
    if !directory {
        // A hard link could alias someone else's file even if the leaf is
        // neither a symlink nor a reparse point. Sidecars have exactly one link.
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(handle(file), &mut info) }.map_err(|_| AttachmentError::Unavailable)?;
        if info.nNumberOfLinks != 1 {
            return Err(AttachmentError::Unavailable);
        }
    }
    Ok(m)
}

fn pin_chain(path: &Path, create_leaf: bool) -> Result<Vec<File>, AttachmentError> {
    let parts: Vec<_> = path.components().collect();
    let [Component::Prefix(prefix), Component::RootDir, children @ ..] = parts.as_slice() else {
        return Err(AttachmentError::Unavailable);
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return Err(AttachmentError::Unavailable);
    }
    let mut at = PathBuf::from(prefix.as_os_str());
    at.push(r"\");
    // A drive letter alone can also name a mapped network device.
    let drive = unsafe { GetDriveTypeW(&HSTRING::from(at.as_path())) };
    if !matches!(drive, DRIVE_FIXED | DRIVE_REMOVABLE) {
        return Err(AttachmentError::Unavailable);
    }
    let mut pins = vec![pin(&at)?];
    for (i, part) in children.iter().enumerate() {
        let Component::Normal(name) = part else { return Err(AttachmentError::Unavailable) };
        if name.to_string_lossy().contains(':') {
            return Err(AttachmentError::Unavailable);
        }
        at.push(name);
        let dir = match pin(&at) {
            Err(AttachmentError::Missing) if create_leaf && i + 1 == children.len() => {
                match fs::create_dir(&at) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(read_error(e)),
                }
                pin(&at)?
            }
            other => other?,
        };
        pins.push(dir);
    }
    Ok(pins)
}

fn pin(path: &Path) -> Result<File, AttachmentError> {
    // OPEN_REPARSE_POINT avoids following the current leaf; already opened
    // plain ancestors stay pinned against writes/rename/deletion while read
    // or publish resolves the following component.
    let f = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
        .map_err(read_error)?;
    ordinary(&f, true)?;
    Ok(f)
}

fn ensure_quota(root: &Path, added: usize, count_cap: usize, byte_cap: u64) -> Result<(), AttachmentError> {
    let mut total = added as u64;
    let mut count = 0;
    for entry in fs::read_dir(root).map_err(read_error)? {
        let e = entry.map_err(read_error)?;
        if e.file_name() == LOCK_FILE {
            continue;
        }
        count += 1;
        if count >= count_cap {
            return Err(AttachmentError::Full);
        }
        // DirEntry::metadata does not follow symbolic links. Unknown foreign
        // entries are never opened or erased, but cannot enlarge the quota.
        let m = e.metadata().map_err(read_error)?;
        if !m.is_file() || (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(AttachmentError::Unavailable);
        }
        total = total.checked_add(m.len()).ok_or(AttachmentError::Full)?;
        if total > byte_cap {
            return Err(AttachmentError::Full);
        }
    }
    if total > byte_cap { Err(AttachmentError::Full) } else { Ok(()) }
}

fn publish(staged: &File, dest: &Path) -> io::Result<()> {
    let name: Vec<u16> = dest.as_os_str().encode_wide().collect();
    let bytes = name.len().checked_mul(2).and_then(|n| u32::try_from(n).ok()).ok_or_else(|| io::Error::other("attachment path length"))?;
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let used = offset + bytes as usize + 2; // zero terminator outside FileNameLength.
    let mut data = vec![0usize; used.div_ceil(std::mem::size_of::<usize>())];
    let p = data.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // The backing buffer is pointer-aligned and has the full Windows ABI
    // header and trailing UTF-16. ReplaceIfExists and RootDirectory are zero.
    unsafe {
        (*p).FileNameLength = bytes;
        std::ptr::copy_nonoverlapping(name.as_ptr(), data.as_mut_ptr().cast::<u8>().add(offset).cast::<u16>(), name.len());
        SetFileInformationByHandle(handle(staged), FileRenameInfo, p.cast(), used as u32)
    }
    .map_err(io::Error::from)
}

fn discard(staged: &File) {
    let remove = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // This is the original create_new handle, never a path which may have
    // been replaced. No committed user attachment is ever auto-collected.
    let _ = unsafe { SetFileInformationByHandle(handle(staged), FileDispositionInfo, (&raw const remove).cast(), std::mem::size_of_val(&remove) as u32) };
}

fn png_size(bytes: &[u8]) -> Result<(u32, u32), AttachmentError> {
    if bytes.len() > MAX_PNG_BYTES {
        return Err(AttachmentError::TooLarge);
    }
    let bytes = bytes.strip_prefix(PNG).ok_or(AttachmentError::InvalidImage)?;
    let mut at = 0usize;
    let mut shape = None;
    let mut idat = false;
    for _ in 0..4096 {
        let n = u32::from_be_bytes(bytes.get(at..at + 4).and_then(|v| v.try_into().ok()).ok_or(AttachmentError::InvalidImage)?) as usize;
        let end = at.checked_add(12).and_then(|a| a.checked_add(n)).ok_or(AttachmentError::InvalidImage)?;
        let chunk = &bytes.get(at..end).ok_or(AttachmentError::InvalidImage)?[4..];
        let tag = &chunk[..4];
        let data = &chunk[4..4 + n];
        let crc = u32::from_be_bytes(chunk[4 + n..].try_into().map_err(|_| AttachmentError::InvalidImage)?);
        if !tag.iter().all(u8::is_ascii_alphabetic) || crc32(&chunk[..4 + n]) != crc {
            return Err(AttachmentError::InvalidImage);
        }
        match tag {
            b"IHDR" if at == 0 && n == 13 => {
                let w = u32::from_be_bytes(data[..4].try_into().map_err(|_| AttachmentError::InvalidImage)?);
                let h = u32::from_be_bytes(data[4..8].try_into().map_err(|_| AttachmentError::InvalidImage)?);
                if w == 0 || h == 0 {
                    return Err(AttachmentError::InvalidImage);
                }
                if w > MAX_EDGE || h > MAX_EDGE || u64::from(w) * u64::from(h) > MAX_PIXELS {
                    return Err(AttachmentError::TooLarge);
                }
                if !matches!((data[8], data[9]), (8, 2 | 6)) || data[10..] != [0, 0, 0] {
                    return Err(AttachmentError::InvalidImage);
                }
                shape = Some((w, h));
            }
            b"IHDR" | b"acTL" | b"fcTL" | b"fdAT" => return Err(AttachmentError::InvalidImage),
            _ if shape.is_none() => return Err(AttachmentError::InvalidImage),
            b"IDAT" => idat |= n > 0,
            b"IEND" if n == 0 && end == bytes.len() && idat => return shape.ok_or(AttachmentError::InvalidImage),
            b"IEND" => return Err(AttachmentError::InvalidImage),
            _ if tag[0].is_ascii_lowercase() => {}
            _ => return Err(AttachmentError::InvalidImage),
        }
        at = end;
    }
    Err(AttachmentError::InvalidImage)
}

fn crc32(bytes: &[u8]) -> u32 {
    const fn table() -> [u32; 256] {
        let mut a = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut n = i as u32;
            let mut bit = 0;
            while bit < 8 {
                n = if n & 1 == 0 { n >> 1 } else { (n >> 1) ^ 0xedb88320 };
                bit += 1;
            }
            a[i] = n;
            i += 1;
        }
        a
    }
    const T: [u32; 256] = table();
    !bytes.iter().fold(u32::MAX, |a, &b| (a >> 8) ^ T[((a ^ u32::from(b)) & 255) as usize])
}

#[cfg(test)]
pub(super) fn fixture_png() -> Vec<u8> {
    fn chunk(into: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
        into.extend((data.len() as u32).to_be_bytes());
        let from = into.len();
        into.extend(name);
        into.extend(data);
        into.extend(crc32(&into[from..]).to_be_bytes());
    }
    let mut out = PNG.to_vec();
    chunk(&mut out, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
    let row = [0u8, 255, 30, 0, 255];
    let mut zlib = vec![0x78, 0x01, 1, 5, 0, 0xfa, 0xff];
    zlib.extend(row);
    let (a, b) = row.iter().fold((1u32, 0u32), |(a, b), &x| ((a + u32::from(x)) % 65521, (b + a + u32::from(x)) % 65521));
    zlib.extend(((b << 16) | a).to_be_bytes());
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(tag: &str) -> (PathBuf, ImageStore) {
        let root = crate::kept::test_file(tag);
        fs::create_dir(&root).unwrap();
        let store = ImageStore::for_notes_file(&root.join("notes.json")).unwrap();
        (root, store)
    }

    fn image() -> ImagePayload {
        ImagePayload { data: fixture_png(), width: 1, height: 1 }
    }

    #[test]
    fn ids_are_canonical_opaque_and_local_paths_are_required() {
        let id = "0123456789abcdeffedcba9876543210";
        assert_eq!(AttachmentId::parse(id).unwrap().to_string(), id);
        for invalid in ["", "..", "../notes.json", r"\\device\pipe\file", "file:secret", "0123456789ABCDEFFEDCBA9876543210", "0123456789abcdeffedcba9876543210.png"] {
            assert!(AttachmentId::parse(invalid).is_none());
        }
        for bad_root in [r"relative\notes.json", r"\\server\share\notes.json", r"C:\data\..\notes.json", r"C:\data\notes.json:ads"] {
            assert!(ImageStore::for_notes_file(Path::new(bad_root)).is_err());
        }
    }

    #[test]
    fn a_validated_image_round_trips_privately_and_tampering_never_resolves() {
        let (root, store) = setup("image-sidecar-roundtrip");
        let id = store.commit(image()).unwrap();
        let p = store.root.join(id.filename());
        let disk = fs::read(&p).unwrap();
        assert!(disk.starts_with(MAGIC));
        assert!(!disk.windows(PNG.len()).any(|w| w == PNG));
        let loaded = store.load(id).unwrap();
        assert_eq!((loaded.width, loaded.height, loaded.data), (1, 1, fixture_png()));
        let other = AttachmentId::new().unwrap();
        let wrong = store.root.join(other.filename());
        fs::write(&wrong, &disk).unwrap();
        assert!(matches!(store.load(other), Err(AttachmentError::InvalidImage)));
        fs::remove_file(wrong).unwrap();
        fs::remove_file(p).unwrap();
        fs::remove_file(store.root.join(LOCK_FILE)).unwrap();
        fs::remove_dir(store.root).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn parses_only_bounded_intact_static_pngs() {
        let bytes = fixture_png();
        assert_eq!(png_size(&bytes), Ok((1, 1)));
        let mut bad = bytes.clone();
        bad[17] ^= 1;
        assert_eq!(png_size(&bad), Err(AttachmentError::InvalidImage));
        let mut giant = bytes;
        giant[16..20].copy_from_slice(&(MAX_EDGE + 1).to_be_bytes());
        let crc = crc32(&giant[12..29]);
        giant[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(png_size(&giant), Err(AttachmentError::TooLarge));
        assert_eq!(png_size(&vec![0; MAX_PNG_BYTES + 1]), Err(AttachmentError::TooLarge));
        let (root, store) = setup("image-invalid-size");
        let mut mismatch = image();
        mismatch.height = 2;
        assert_eq!(store.commit(mismatch), Err(AttachmentError::InvalidImage));
        assert!(!store.root.exists());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn publish_is_atomic_nonclobber_and_discard_only_removes_owned_staging() {
        let (root, store) = setup("image-publish-collision");
        let pins = pin_chain(&store.root, true).unwrap();
        let final_file = store.root.join("existing");
        let stage_file = store.root.join("test.stage");
        fs::write(&final_file, b"original test bytes").unwrap();
        let mut stage = OpenOptions::new().write(true).create_new(true).share_mode(0).access_mode(GENERIC_WRITE.0 | DELETE.0).open(&stage_file).unwrap();
        stage.write_all(b"new bytes").unwrap();
        stage.sync_all().unwrap();
        assert!(publish(&stage, &final_file).is_err());
        discard(&stage);
        drop(stage);
        assert!(!stage_file.exists());
        assert_eq!(fs::read(&final_file).unwrap(), b"original test bytes");
        drop(pins);
        fs::remove_file(final_file).unwrap();
        fs::remove_dir(store.root).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn committed_orphans_count_toward_both_quota_limits() {
        let (root, store) = setup("image-quota");
        fs::create_dir(&store.root).unwrap();
        let a = store.root.join("orphan.png.sealed");
        fs::write(&a, b"12345").unwrap();
        let b = store.root.join("abandoned.stage");
        fs::write(&b, b"123").unwrap();
        assert_eq!(ensure_quota(&store.root, 3, 3, 11), Ok(()));
        assert_eq!(ensure_quota(&store.root, 3, 2, 10_000), Err(AttachmentError::Full));
        assert_eq!(ensure_quota(&store.root, 3, 99, 10), Err(AttachmentError::Full));
        assert_eq!(fs::read(&a).unwrap(), b"12345");
        assert_eq!(fs::read(&b).unwrap(), b"123");
        fs::remove_file(a).unwrap();
        fs::remove_file(b).unwrap();
        fs::remove_dir(store.root).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn sidecar_does_not_follow_an_alternate_file_or_directory() {
        let (root, store) = setup("image-link-policy");
        fs::create_dir(&store.root).unwrap();
        let outside = root.join("synthetic-neighbor");
        fs::write(&outside, b"unrelated synthetic file").unwrap();
        let id = AttachmentId::new().unwrap();
        let link = store.root.join(id.filename());
        fs::hard_link(&outside, &link).unwrap();
        assert!(matches!(store.load(id), Err(AttachmentError::Unavailable)));
        fs::remove_file(link).unwrap();
        fs::remove_dir(&store.root).unwrap();
        let neighbor = root.join("synthetic-neighbor-dir");
        fs::create_dir(&neighbor).unwrap();
        match std::os::windows::fs::symlink_dir(&neighbor, &store.root) {
            Ok(()) => {
                assert!(matches!(store.load(id), Err(AttachmentError::Unavailable)));
                assert_eq!(store.commit(image()), Err(AttachmentError::Unavailable));
                fs::remove_dir(&store.root).unwrap();
            }
            Err(e) if matches!(e.raw_os_error(), Some(1314 | 5)) => eprintln!("OS denied creating a synthetic symlink; hardlink check still ran."),
            Err(e) => panic!("unexpected synthetic symlink error: {e}"),
        }
        assert!(fs::read_dir(&neighbor).unwrap().next().is_none());
        assert_eq!(fs::read(&outside).unwrap(), b"unrelated synthetic file");
        fs::remove_file(outside).unwrap();
        fs::remove_dir(neighbor).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
