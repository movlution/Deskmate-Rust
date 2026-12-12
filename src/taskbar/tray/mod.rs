//! The notification area: icons apps add with `Shell_NotifyIcon`. Apps
//! send them to the first `Shell_TrayWnd` window; while our taskbar runs
//! that is ours, and every message is passed on to Windows' own.

pub mod click;
pub mod held;
pub mod host;
pub mod parse;
pub mod settings;
pub mod store;

/// A 32-bit handle from a tray message as a real one (handles are
/// sign-extended).
pub fn wide_handle(v: u32) -> isize {
    v as i32 as isize
}

/// Windows' own signs, sent as tray icons but never listed with the apps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sign {
    /// Volume, network and battery (the notch has them), and Meet Now.
    Replaced,
    /// "Microphone in use" and "location in use": always in sight, on the
    /// bar itself, while something listens.
    Privacy,
}

// {7820aeNN-23e3-4229-82c1-e41cb67d5b9c}: NN says which sign it is.
const FAMILY: u128 = 0x9c5b_7db6_1ce4_c182_4229_23e3;
const MIC: u32 = 0x7820_ae82;
const LOCATION: u32 = 0x7820_ae77;

pub const MIC_SETTINGS: &str = "ms-settings:sound-defaultinputproperties";

/// "Microphone in use".
pub fn is_mic_sign(id: parse::TrayId) -> bool {
    matches!(id, parse::TrayId::Guid(g) if g >> 32 == FAMILY && g as u32 == MIC)
}

/// The settings page a click on one of Windows' signs opens: they belong to
/// Explorer's own bar, so a click passed on to them does nothing.
pub fn sign_page(id: parse::TrayId) -> Option<&'static str> {
    (windows_sign(id) == Some(Sign::Privacy)).then(|| if is_mic_sign(id) { MIC_SETTINGS } else { "ms-settings:privacy-location" })
}

/// Which of Windows' own signs an icon is, if any.
pub fn windows_sign(id: parse::TrayId) -> Option<Sign> {
    let parse::TrayId::Guid(g) = id else { return None };
    if g >> 32 != FAMILY {
        return None;
    }
    match g as u32 {
        0x7820_ae73 | 0x7820_ae74 | 0x7820_ae75 | 0x7820_ae83 => Some(Sign::Replaced),
        LOCATION | MIC => Some(Sign::Privacy),
        _ => None,
    }
}

/// The icons on the bar and those under "^", each in the order apps added
/// them. Hidden icons show nowhere, nor do signs the notch replaces.
pub fn split_icons<I: Clone>(icons: &[store::TrayIcon<I>], mut promoted: impl FnMut(&store::TrayIcon<I>) -> bool) -> (Vec<store::TrayIcon<I>>, Vec<store::TrayIcon<I>>) {
    let visible = icons.iter().filter(|t| !t.hidden && windows_sign(t.id) != Some(Sign::Replaced));
    let (shown, more): (Vec<_>, Vec<_>) = visible.cloned().partition(|t| windows_sign(t.id) == Some(Sign::Privacy) || promoted(t));
    (shown, more)
}

#[cfg(test)]
mod tests {
    use super::parse::TrayId;
    use super::store::TrayIcon;
    use super::*;

    fn icon(uid: u32, hidden: bool) -> TrayIcon<u8> {
        TrayIcon { id: TrayId::Window(1, uid), hwnd: 1, uid, callback: 0, icon: None, tip: String::new(), hidden, version: 0, exe: String::new() }
    }

    #[test]
    fn mic_in_use_stays_in_sight_and_signs_the_notch_has_go() {
        let sign = |n: &str| TrayIcon { id: TrayId::Guid(settings::guid_from_text(&format!("{{7820ae{n}-23e3-4229-82c1-e41cb67d5b9c}}")).unwrap()), ..icon(1, false) };
        let split = |t: TrayIcon<u8>| {
            let (shown, more) = split_icons(&[t], |_| false);
            (shown.len(), more.len())
        };
        // Microphone and location in use: on the bar, whatever the settings say.
        assert_eq!((split(sign("82")), split(sign("77"))), ((1, 0), (1, 0)));
        // Volume, network and battery: the notch has them.
        assert_eq!((split(sign("73")), split(sign("74")), split(sign("75"))), ((0, 0), (0, 0), (0, 0)));
        // A click on them opens their settings; others' clicks are their own.
        assert_eq!(sign_page(sign("82").id), Some(MIC_SETTINGS));
        assert_eq!(sign_page(sign("77").id), Some("ms-settings:privacy-location"));
        assert_eq!((sign_page(sign("78").id), sign_page(icon(1, false).id)), (None, None));
        assert!(is_mic_sign(sign("82").id) && !is_mic_sign(sign("77").id));
        // "Safely remove hardware" and Windows Security are ordinary icons.
        assert_eq!((split(sign("78")), split(sign("76"))), ((0, 1), (0, 1)));
    }

    #[test]
    fn hidden_icons_show_nowhere_and_promoted_ones_sit_on_the_bar() {
        let all = [icon(1, false), icon(2, true), icon(3, false), icon(4, false)];
        let (shown, more) = split_icons(&all, |t| t.uid == 1 || t.uid == 4 || t.uid == 2);
        assert_eq!(shown.iter().map(|t| t.uid).collect::<Vec<_>>(), vec![1, 4]);
        assert_eq!(more.iter().map(|t| t.uid).collect::<Vec<_>>(), vec![3]);
    }
}
