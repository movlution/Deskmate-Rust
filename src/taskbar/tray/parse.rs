//! What `Shell_NotifyIcon` sends the taskbar, as it arrives in
//! `WM_COPYDATA`: a signature, the operation, then a `NOTIFYICONDATAW` in
//! its 32-bit layout (handles are 32 bits wide whatever the app's bitness).

use crate::layout::RectI;

pub const TRAY_SIGNATURE: u32 = 0x3475_3423;

pub const NIM_ADD: u32 = 0;
pub const NIM_MODIFY: u32 = 1;
pub const NIM_DELETE: u32 = 2;
pub const NIM_SETFOCUS: u32 = 3;
pub const NIM_SETVERSION: u32 = 4;

pub const NIF_MESSAGE: u32 = 0x1;
pub const NIF_ICON: u32 = 0x2;
pub const NIF_TIP: u32 = 0x4;
pub const NIF_STATE: u32 = 0x8;
pub const NIF_GUID: u32 = 0x20;

pub const NIS_HIDDEN: u32 = 0x1;

/// One `Shell_NotifyIcon` call.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrayMsg {
    pub op: u32,
    pub flags: u32,
    pub hwnd: u32,
    pub uid: u32,
    pub callback: u32,
    pub icon: u32,
    pub tip: String,
    pub state: u32,
    pub state_mask: u32,
    pub version: u32,
    pub guid: Option<u128>,
}

/// Which icon a message is about: its GUID when it has one, else its
/// window and id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrayId {
    Guid(u128),
    Window(u32, u32),
}

impl TrayMsg {
    pub fn id(&self) -> TrayId {
        match self.guid {
            Some(g) => TrayId::Guid(g),
            None => TrayId::Window(self.hwnd, self.uid),
        }
    }
}

/// Parses a `dwData == 1` payload; `None` when it is too short or not
/// signed as one.
pub fn parse_tray(bytes: &[u8]) -> Option<TrayMsg> {
    if bytes.len() < HEADER + OFF_TIP || u32_at(bytes, 0)? != TRAY_SIGNATURE {
        return None;
    }
    let op = u32_at(bytes, 4)?;
    let block = &bytes[HEADER..];
    // Only what both the app's size and the payload cover.
    let size = (u32_at(block, 0)? as usize).min(block.len());
    let nid = &block[..size];
    let field = |off: usize| u32_at(nid, off).unwrap_or(0);
    let flags = field(OFF_FLAGS);
    let guid = if flags & NIF_GUID != 0 { u128_at(nid, OFF_GUID) } else { None };
    Some(TrayMsg {
        op,
        flags,
        hwnd: field(OFF_HWND),
        uid: field(OFF_UID),
        callback: field(OFF_CALLBACK),
        icon: field(OFF_ICON),
        tip: text_at(nid, OFF_TIP, TIP_CHARS),
        state: field(OFF_STATE),
        state_mask: field(OFF_STATE_MASK),
        version: field(OFF_VERSION),
        guid,
    })
}

/// Parses a `dwData == 3` payload (an app asking where its icon is):
/// (what it asks for, which icon).
pub fn parse_icon_query(bytes: &[u8]) -> Option<(u32, TrayId)> {
    // [magic][message][size][padding][window][id][GUID]
    let msg = u32_at(bytes, 4)?;
    let (hwnd, uid) = (u32_at(bytes, 16)?, u32_at(bytes, 20)?);
    let id = match u128_at(bytes, 24) {
        Some(g) if g != 0 => TrayId::Guid(g),
        _ => TrayId::Window(hwnd, uid),
    };
    Some((msg, id))
}

/// The payload `parse_icon_query` reads, asking `what` of one window's icon.
pub fn icon_query(what: u32, hwnd: u32, uid: u32) -> Vec<u8> {
    // The size is NOTIFYICONIDENTIFIER's in 32-bit form; no GUID.
    let head = [TRAY_SIGNATURE, what, 32, 0, hwnd, uid, 0, 0, 0, 0];
    head.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub const ABM_GETSTATE: u32 = 4;
pub const ABM_GETTASKBARPOS: u32 = 5;
pub const ABM_GETAUTOHIDEBAR: u32 = 7;
pub const ABM_GETAUTOHIDEBAREX: u32 = 11;

pub const ABS_AUTOHIDE: u32 = 1;
pub const ABS_ALWAYSONTOP: u32 = 2;

pub const ABMDATA_LEN: usize = 64;
pub const AB_SHARED_LEN: usize = 40;

/// Wire payload of an appbar query sent through `WM_COPYDATA` (`dwData == 0`).
/// Windows' shell runtime sends the normalized 40-byte `APPBARDATA` header
/// inside a 64-byte `ABMDATA` packet from both 64-bit and WOW64 32-bit callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppBarQuery {
    pub hwnd: u32,
    pub edge: u32,
    pub rect: RectI,
    pub message: u32,
    pub shared_mem: u64,
    pub source_pid: u32,
}

/// Decodes a `WM_COPYDATA` (`dwData == 0`) appbar query packet.
pub fn parse_appbar_query(b: &[u8]) -> Option<AppBarQuery> {
    if b.len() != ABMDATA_LEN || u32_at(b, 0) != Some(AB_SHARED_LEN as u32) {
        return None;
    }
    Some(AppBarQuery {
        hwnd: u32_at(b, 4)?,
        edge: u32_at(b, 12)?,
        rect: RectI { left: i32_at(b, 16)?, top: i32_at(b, 20)?, right: i32_at(b, 24)?, bottom: i32_at(b, 28)? },
        message: u32_at(b, 40)?,
        shared_mem: u64_at(b, 48)?,
        source_pid: u32_at(b, 56)?,
    })
}

/// Updates the shared-memory 40-byte appbar header returned for `ABM_GETTASKBARPOS`.
pub fn write_taskbar_pos_shared(buf: &mut [u8], hwnd: u32, edge: u32, rect: RectI) -> bool {
    if buf.len() < AB_SHARED_LEN || u32_at(buf, 0) != Some(AB_SHARED_LEN as u32) {
        return false;
    }
    buf[4..8].copy_from_slice(&hwnd.to_le_bytes());
    buf[12..16].copy_from_slice(&edge.to_le_bytes());
    buf[16..20].copy_from_slice(&rect.left.to_le_bytes());
    buf[20..24].copy_from_slice(&rect.top.to_le_bytes());
    buf[24..28].copy_from_slice(&rect.right.to_le_bytes());
    buf[28..32].copy_from_slice(&rect.bottom.to_le_bytes());
    true
}

/// Picks the index in `monitors` overlapping `query_rect`, falling back to
/// `primary` only when `query_rect` is empty (as in `ABM_GETAUTOHIDEBAR`).
pub fn match_monitor_bar(query_rect: RectI, monitors: &[RectI], primary: usize) -> Option<usize> {
    if monitors.is_empty() {
        return None;
    }
    if query_rect.width() <= 0 || query_rect.height() <= 0 {
        return (primary < monitors.len()).then_some(primary);
    }
    monitors
        .iter()
        .enumerate()
        .filter_map(|(i, m)| {
            let w = (query_rect.right.min(m.right) - query_rect.left.max(m.left)).max(0);
            let h = (query_rect.bottom.min(m.bottom) - query_rect.top.max(m.top)).max(0);
            let area = i64::from(w) * i64::from(h);
            (area > 0).then_some((area, i))
        })
        .max_by_key(|&(area, _)| area)
        .map(|(_, i)| i)
}

/// `[signature][op]` before the icon data.
const HEADER: usize = 8;
const OFF_HWND: usize = 4;
const OFF_UID: usize = 8;
const OFF_FLAGS: usize = 12;
const OFF_CALLBACK: usize = 16;
const OFF_ICON: usize = 20;
const OFF_TIP: usize = 24;
const TIP_CHARS: usize = 128;
const OFF_STATE: usize = 280;
const OFF_STATE_MASK: usize = 284;
const OFF_VERSION: usize = 800;
const OFF_GUID: usize = 936;

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

fn i32_at(b: &[u8], off: usize) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off + 8)?.try_into().ok()?))
}

fn u128_at(b: &[u8], off: usize) -> Option<u128> {
    Some(u128::from_le_bytes(b.get(off..off + 16)?.try_into().ok()?))
}

/// UTF-16 text of at most `max` characters, up to its terminator or the
/// end of `b`.
fn text_at(b: &[u8], off: usize, max: usize) -> String {
    let units: Vec<u16> = b.get(off..).unwrap_or_default().chunks_exact(2).take(max).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A payload as `Shell_NotifyIcon` sends it, cut to `8 + cb_size`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nid(op: u32, cb_size: u32, flags: u32, hwnd: u32, uid: u32, cb: u32, icon: u32, tip: &str, state: u32, mask: u32, version: u32, guid: Option<u128>) -> Vec<u8> {
        let mut b = vec![0u8; 8 + 956];
        let put = |b: &mut Vec<u8>, off: usize, v: u32| b[8 + off..8 + off + 4].copy_from_slice(&v.to_le_bytes());
        b[0..4].copy_from_slice(&TRAY_SIGNATURE.to_le_bytes());
        b[4..8].copy_from_slice(&op.to_le_bytes());
        put(&mut b, 0, cb_size);
        put(&mut b, 4, hwnd);
        put(&mut b, 8, uid);
        put(&mut b, 12, flags | if guid.is_some() { NIF_GUID } else { 0 });
        put(&mut b, 16, cb);
        put(&mut b, 20, icon);
        for (i, u) in tip.encode_utf16().take(127).enumerate() {
            b[8 + 24 + i * 2..8 + 26 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        put(&mut b, 280, state);
        put(&mut b, 284, mask);
        put(&mut b, 800, version);
        if let Some(g) = guid {
            b[8 + 936..8 + 952].copy_from_slice(&g.to_le_bytes());
        }
        b.truncate(8 + cb_size as usize);
        b
    }

    #[test]
    fn an_icon_query_reads_back() {
        let q = icon_query(2, 0xFFFF_0001, 7);
        assert_eq!((q.len(), parse_icon_query(&q)), (40, Some((2, TrayId::Window(0xFFFF_0001, 7)))));
    }

    #[test]
    fn parse_reads_an_add_with_tip_icon_and_callback() {
        let m = parse_tray(&nid(0, 956, 1 | 2 | 4, 0x1234, 7, 0x8001, 0x99, "Hi", 0, 0, 0, None)).unwrap();
        assert_eq!((m.op, m.hwnd, m.uid, m.callback, m.icon, m.tip.as_str(), m.guid), (0, 0x1234, 7, 0x8001, 0x99, "Hi", None));
    }

    #[test]
    fn parse_accepts_v1_sized_data() {
        let m = parse_tray(&nid(0, 152, 4, 1, 2, 0, 0, "Old app tip", 1, 1, 4, Some(5))).unwrap();
        assert_eq!((m.tip.as_str(), m.state, m.version, m.guid), ("Old app tip", 0, 0, None));
    }

    #[test]
    fn parse_rejects_a_wrong_signature() {
        let mut b = nid(0, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, None);
        b[0] = 0;
        assert!(parse_tray(&b).is_none());
    }

    #[test]
    fn parse_rejects_a_payload_too_short_for_the_icon() {
        let b = nid(0, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, None);
        assert!(parse_tray(&b[..8 + 23]).is_none());
        assert!(parse_tray(&b[..8 + 24]).is_some());
    }

    #[test]
    fn parse_reads_a_guid_only_under_its_flag() {
        let m = parse_tray(&nid(1, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, Some(0xABCD))).unwrap();
        assert_eq!((m.guid, m.id()), (Some(0xABCD), TrayId::Guid(0xABCD)));
        let mut b = nid(1, 956, 0, 1, 1, 0, 0, "", 0, 0, 0, Some(0xABCD));
        b[8 + 12] &= !(NIF_GUID as u8);
        assert_eq!(parse_tray(&b).unwrap().id(), TrayId::Window(1, 1));
    }

    fn query(msg: u32, hwnd: u32, uid: u32, guid: u128) -> Vec<u8> {
        let mut b = Vec::new();
        // As Windows 11 sends it: 4 bytes of padding before the window.
        for v in [TRAY_SIGNATURE, msg, 32, 0, hwnd, uid] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&guid.to_le_bytes());
        b
    }

    #[test]
    fn icon_query_reads_message_and_identity() {
        assert_eq!(parse_icon_query(&query(2, 5, 6, 0)), Some((2, TrayId::Window(5, 6))));
        assert_eq!(parse_icon_query(&query(1, 5, 6, 9)), Some((1, TrayId::Guid(9))));
        assert_eq!(parse_icon_query(&query(1, 5, 6, 9)[..20]), None);
    }

    fn appbar_packet(cb_size: u32, msg: u32, edge: u32, rect: RectI, shared_mem: u64, pid: u32) -> Vec<u8> {
        let mut b = vec![0u8; ABMDATA_LEN];
        b[0..4].copy_from_slice(&cb_size.to_le_bytes());
        b[4..8].copy_from_slice(&0x1234u32.to_le_bytes());
        b[12..16].copy_from_slice(&edge.to_le_bytes());
        b[16..20].copy_from_slice(&rect.left.to_le_bytes());
        b[20..24].copy_from_slice(&rect.top.to_le_bytes());
        b[24..28].copy_from_slice(&rect.right.to_le_bytes());
        b[28..32].copy_from_slice(&rect.bottom.to_le_bytes());
        b[40..44].copy_from_slice(&msg.to_le_bytes());
        b[48..56].copy_from_slice(&shared_mem.to_le_bytes());
        b[56..60].copy_from_slice(&pid.to_le_bytes());
        b
    }

    #[test]
    fn appbar_query_parses_and_updates_shared_position() {
        let mon = RectI { left: -1920, top: 0, right: 0, bottom: 1080 };
        let pkt = appbar_packet(AB_SHARED_LEN as u32, ABM_GETTASKBARPOS, 3, mon, 0xABCD_EF01, 4242);
        let q = parse_appbar_query(&pkt).unwrap();
        assert_eq!(q, AppBarQuery { hwnd: 0x1234, edge: 3, rect: mon, message: ABM_GETTASKBARPOS, shared_mem: 0xABCD_EF01, source_pid: 4242 });
        assert!(parse_appbar_query(&pkt[..63]).is_none());
        assert!(parse_appbar_query(&appbar_packet(48, ABM_GETSTATE, 3, mon, 0, 1)).is_none());

        let mut shared = vec![0u8; AB_SHARED_LEN];
        shared[0..4].copy_from_slice(&(AB_SHARED_LEN as u32).to_le_bytes());
        let bar = RectI { left: 0, top: 1043, right: 1920, bottom: 1080 };
        assert!(write_taskbar_pos_shared(&mut shared, 0x9988, 3, bar));
        assert_eq!(u32_at(&shared, 4), Some(0x9988));
        assert_eq!(u32_at(&shared, 12), Some(3));
        assert_eq!((i32_at(&shared, 16), i32_at(&shared, 20), i32_at(&shared, 24), i32_at(&shared, 28)), (Some(0), Some(1043), Some(1920), Some(1080)));
        assert!(!write_taskbar_pos_shared(&mut shared[..39], 1, 3, bar));
    }

    #[test]
    fn monitor_bar_matcher_prefers_overlapping_display_and_handles_empty_rect() {
        let primary = RectI { left: 0, top: 0, right: 1920, bottom: 1080 };
        let left = RectI { left: -1920, top: 0, right: 0, bottom: 1080 };
        let mons = [left, primary];
        assert_eq!(match_monitor_bar(RectI::default(), &mons, 1), Some(1));
        assert_eq!(match_monitor_bar(left, &mons, 1), Some(0));
        assert_eq!(match_monitor_bar(RectI { left: -800, top: 100, right: 100, bottom: 500 }, &mons, 1), Some(0));
        assert_eq!(match_monitor_bar(RectI { left: 3000, top: 0, right: 4000, bottom: 1000 }, &mons, 1), None);
        assert_eq!(match_monitor_bar(RectI::default(), &[], 0), None);
    }
}
