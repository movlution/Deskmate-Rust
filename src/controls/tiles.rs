//! What Quick Controls offers, shared by the notch's tab and the dock's
//! Quick Settings: the tiles, the detail lists, the sliders' actions, and the
//! glyphs and colours for volume, battery and Wi-Fi.

use super::access::AccessItem;
use super::mixer::MixerId;
use super::project::{self, ProjectMode};
use super::service::{ControlAction, ControlsState, DetailKind};
use crate::i18n::tr;
use crate::config::{Rgba, Theme};

/// Slider updates go out at most this often while dragging (~30 Hz).
const SEND_EVERY_MS: u64 = 33;
pub(super) const GLYPH_MUTE: char = '\u{E74F}';
pub(super) const GLYPH_VOLUME: [char; 4] = ['\u{E992}', '\u{E993}', '\u{E994}', '\u{E995}'];
pub(super) const GLYPH_BATTERY_FULL: char = '\u{E83F}';
pub(super) const GLYPH_BATTERY_0: u32 = 0xE850;
pub(super) const GLYPH_CHARGING_0: u32 = 0xE85A;
const GLYPH_CHARGING_9: char = '\u{E83E}';
const GLYPH_CHARGING_FULL: char = '\u{EA93}';
/// A charging battery is green, as on a phone; darker on a light theme,
/// where the bright one would be faint.
pub(super) const CHARGING: Rgba = Rgba(0x34, 0xC7, 0x59, 0xFF);
pub(super) const CHARGING_ON_LIGHT: Rgba = Rgba(0x24, 0x8A, 0x3D, 0xFF);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slider {
    Volume,
    Brightness,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileId {
    Wifi,
    Bluetooth,
    Airplane,
    Accessibility,
    EnergySaver,
    LiveCaptions,
    NightLight,
    Hotspot,
    Nearby,
    Cast,
    Project,
    Mic,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CtlAction {
    /// A slider's region; dragging it reports `Slide`.
    Slider(Slider),
    /// Dragged to a fraction; `true` when released.
    Slide(Slider, f32, bool),
    SpeakerMute,
    CycleScreen(u64),
    ShowOutputs,
    PickOutput(usize),
    ScrollOutputs(i32),
    OpenMixer,
    CloseMixer,
    MixerSlider(MixerId),
    MixerSlide(MixerId, f32, bool),
    MixerMute(MixerId),
    ScrollMixer(i32),
    /// The tile's switch.
    Toggle(TileId),
    /// The tile's › part, or a tile that opens something.
    More(TileId),
    Page(usize),
    Settings,
    /// Back from an in-island page to the tiles.
    Back,
    Rescan,
    /// The page's "More … settings" link.
    MoreSettings,
    /// The button under an empty page's text (see `detail_help`).
    Help,
    WifiRow(usize),
    BtRow(usize),
    AccessRow(AccessItem),
    ProjectRow(ProjectMode),
    CastRow,
}

/// What sits at the right end of a page row.
#[derive(Clone, Debug, PartialEq)]
pub enum RowControl {
    None,
    Switch(bool),
    Button(&'static str),
}

/// One row of an in-island page (a network, a device, a switch).
#[derive(Clone, Debug, PartialEq)]
pub struct DetailRow {
    pub glyph: char,
    pub title: String,
    pub sub: Option<String>,
    /// Highlighted like Windows' connected or current row.
    pub selected: bool,
    pub control: RowControl,
    pub action: Option<CtlAction>,
}

pub(crate) const WIFI_BARS: [char; 5] = ['\u{E871}', '\u{E872}', '\u{E873}', '\u{E874}', '\u{E701}'];

fn row(glyph: char, title: &str, sub: Option<String>, selected: bool, control: RowControl, action: Option<CtlAction>) -> DetailRow {
    DetailRow { glyph, title: title.to_string(), sub, selected, control, action }
}

fn wifi_rows(st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    st.networks
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let sub = match (pending == Some(n.ssid.as_str()), n.connected, n.secure) {
                (true, _, _) => tr("Working on it…"),
                (_, true, true) => tr("Connected, secured"),
                (_, true, false) => tr("Connected"),
                (_, false, true) => tr("Secured"),
                (_, false, false) => tr("Open network"),
            };
            let button = if n.connected { tr("Disconnect") } else { tr("Connect") };
            let glyph = WIFI_BARS[usize::from(n.bars.min(4))];
            row(glyph, &n.ssid, Some(sub.into()), n.connected, RowControl::Button(button), Some(CtlAction::WifiRow(i)))
        })
        .collect()
}

fn bt_rows(st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    st.bt_devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let sub = if pending == Some(d.address.as_str()) {
                tr("Working on it…")
            } else if d.connected {
                tr("Connected")
            } else {
                tr("Paired")
            };
            let glyph = if d.audio { '\u{E7F6}' } else { '\u{E702}' };
            let (control, action) =
                if d.audio { (RowControl::Button(if d.connected { tr("Disconnect") } else { tr("Connect") }), Some(CtlAction::BtRow(i))) } else { (RowControl::None, None) };
            let caption = if pending != Some(d.address.as_str()) && d.connected {
                d.battery.filter(|&n| n <= 100).map(|n| format!("{sub} · {n}%"))
            } else { None };
            row(glyph, &d.name, Some(caption.unwrap_or_else(|| sub.into())), d.connected, control, action)
        })
        .collect()
}

fn access_rows(st: &ControlsState) -> Vec<DetailRow> {
    let a = &st.access;
    [
        (AccessItem::Magnifier, '\u{E71E}', tr("Magnifier"), a.magnifier),
        (AccessItem::ColorFilters, '\u{E790}', tr("Color filters"), a.color_filters),
        (AccessItem::Narrator, '\u{ED1E}', tr("Narrator"), a.narrator),
        (AccessItem::MonoAudio, '\u{E767}', tr("Mono audio"), a.mono_audio),
        (AccessItem::LiveCaptions, '\u{ED1E}', tr("Live captions"), a.live_captions),
        (AccessItem::StickyKeys, '\u{E765}', tr("Sticky keys"), a.sticky_keys),
        (AccessItem::VoiceAccess, '\u{E720}', tr("Voice access"), a.voice_access),
    ]
    .into_iter()
    .filter_map(|(item, glyph, title, on)| {
        let on = on?;
        Some(row(glyph, title, None, false, RowControl::Switch(on), Some(CtlAction::AccessRow(item))))
    })
    .collect()
}

fn project_rows(st: &ControlsState) -> Vec<DetailRow> {
    project::ALL
        .into_iter()
        .map(|m| {
            let glyph = match m {
                ProjectMode::PcOnly => '\u{E7F8}',
                ProjectMode::Duplicate => '\u{EBC6}',
                ProjectMode::Extend => '\u{E7F4}',
                ProjectMode::SecondOnly => '\u{E7F4}',
            };
            row(glyph, project::label(m), None, st.project == Some(m), RowControl::None, Some(CtlAction::ProjectRow(m)))
        })
        .collect()
}

fn cast_rows(st: &ControlsState) -> Vec<DetailRow> {
    st.cast_targets.iter().map(|n| row('\u{EC15}', n, None, false, RowControl::None, Some(CtlAction::CastRow))).collect()
}

/// The rows of an in-island page for the current state.
pub fn detail_rows(kind: DetailKind, st: &ControlsState, pending: Option<&str>) -> Vec<DetailRow> {
    match kind {
        DetailKind::Wifi => wifi_rows(st, pending),
        DetailKind::Bluetooth => bt_rows(st, pending),
        DetailKind::Accessibility => access_rows(st),
        DetailKind::Project => project_rows(st),
        DetailKind::Cast => cast_rows(st),
        DetailKind::Mixer => Vec::new(),
    }
}

pub(crate) fn detail_title(kind: DetailKind) -> &'static str {
    match kind {
        DetailKind::Wifi => tr("Wi-Fi"),
        DetailKind::Bluetooth => tr("Bluetooth"),
        DetailKind::Accessibility => tr("Accessibility"),
        DetailKind::Project => tr("Project"),
        DetailKind::Cast => tr("Cast"),
        DetailKind::Mixer => tr("Volume mixer"),
    }
}

/// (link text, Windows page) for the page's footer.
pub(crate) fn detail_link(kind: DetailKind) -> (&'static str, &'static str) {
    match kind {
        DetailKind::Wifi => (tr("More Wi-Fi settings"), "ms-settings:network-wifi"),
        DetailKind::Bluetooth => (tr("More Bluetooth settings"), "ms-settings:bluetooth"),
        DetailKind::Accessibility => (tr("More accessibility settings"), "ms-settings:easeofaccess"),
        DetailKind::Project | DetailKind::Cast => (tr("More display settings"), "ms-settings:display"),
        DetailKind::Mixer => (tr("Volume mixer"), "ms-settings:apps-volume"),
    }
}

/// What the page says when it has no rows.
pub(crate) fn detail_empty(kind: DetailKind, st: &ControlsState) -> &'static str {
    match kind {
        DetailKind::Bluetooth if !st.list_ready && st.list_slow => {
            tr("Windows hasn't found your Bluetooth devices. If its own Bluetooth page keeps searching too, Windows can look for the problem.")
        }
        DetailKind::Wifi if !st.list_ready => tr("Looking… Windows may ask for your location first"),
        _ if !st.list_ready => tr("Looking…"),
        DetailKind::Wifi if st.wifi == Some(false) => tr("Wi-Fi is off"),
        DetailKind::Wifi => tr("No networks found"),
        DetailKind::Bluetooth if st.bluetooth == Some(false) => tr("Bluetooth is off"),
        DetailKind::Bluetooth => tr("No paired devices"),
        DetailKind::Cast => tr("No wireless displays found"),
        DetailKind::Accessibility | DetailKind::Project | DetailKind::Mixer => tr("Not available"),
    }
}

/// Windows' troubleshooters, offered when Windows itself is stuck.
const TROUBLESHOOT: &str = "ms-settings:troubleshoot";

/// A button under the empty page's text: (label, Windows page).
pub(crate) fn detail_help(kind: DetailKind, st: &ControlsState) -> Option<(&'static str, &'static str)> {
    (kind == DetailKind::Bluetooth && !st.list_ready && st.list_slow).then_some((tr("Troubleshoot"), TROUBLESHOOT))
}

pub(crate) fn detail_kind_of(id: TileId) -> Option<DetailKind> {
    Some(match id {
        TileId::Wifi => DetailKind::Wifi,
        TileId::Bluetooth => DetailKind::Bluetooth,
        TileId::Accessibility => DetailKind::Accessibility,
        TileId::Project => DetailKind::Project,
        TileId::Cast => DetailKind::Cast,
        _ => return None,
    })
}

/// How a tile looks: on (accent), off, or not on this PC (greyed).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileState {
    On,
    Off,
    Missing,
}

/// What clicking a tile does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TileKind {
    /// The whole tile switches.
    Switch,
    /// Left part switches, › opens more (Wi-Fi, Bluetooth).
    Split,
    /// Opens something; `true` draws a ›.
    Open(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TileSpec {
    pub id: TileId,
    pub glyph: char,
    pub label: String,
    pub state: TileState,
    pub kind: TileKind,
}

pub const TILES_PER_PAGE: usize = 6;

/// Whether a slider value goes out now: always on release, otherwise at
/// most every `SEND_EVERY_MS`.
pub fn should_send(last: Option<u64>, now: u64, done: bool) -> bool {
    done || last.is_none_or(|t| now.saturating_sub(t) >= SEND_EVERY_MS)
}

/// A fresh state from the service, keeping the value under the pointer so a
/// slider being dragged doesn't jump back.
pub fn merged(mut incoming: ControlsState, dragging: Option<(Slider, f32)>) -> ControlsState {
    match dragging {
        Some((Slider::Volume, v)) => incoming.volume = incoming.volume.map(|(_, m)| (v, m)),
        Some((Slider::Brightness, v)) => incoming.brightness = incoming.brightness.map(|_| v),
        None => {}
    }
    incoming
}

fn switch(v: Option<bool>) -> TileState {
    match v {
        Some(true) => TileState::On,
        Some(false) => TileState::Off,
        None => TileState::Missing,
    }
}

/// The tiles in Windows' order (Microphone last), as the state shows them.
pub fn tiles(st: &ControlsState) -> Vec<TileSpec> {
    let t = |id, glyph, label: &str, state, kind| TileSpec { id, glyph, label: label.to_string(), state, kind };
    let wifi_label = st.wifi_name.as_deref().filter(|_| st.wifi == Some(true)).unwrap_or(tr("Wi-Fi"));
    let mic = match st.mic_muted {
        Some(m) => switch(Some(!m)),
        None => TileState::Missing,
    };
    vec![
        t(TileId::Wifi, '\u{E701}', wifi_label, switch(st.wifi), TileKind::Split),
        t(TileId::Bluetooth, '\u{E702}', tr("Bluetooth"), switch(st.bluetooth), TileKind::Split),
        t(TileId::Airplane, '\u{E709}', tr("Airplane mode"), switch(st.airplane), TileKind::Switch),
        t(TileId::Accessibility, '\u{E776}', tr("Accessibility"), TileState::Off, TileKind::Open(true)),
        t(TileId::EnergySaver, '\u{EC0A}', tr("Energy saver"), switch(st.energy_saver), TileKind::Switch),
        t(TileId::LiveCaptions, '\u{ED1E}', tr("Live captions"), switch(st.live_captions), TileKind::Switch),
        t(TileId::NightLight, '\u{E708}', tr("Night light"), switch(st.night_light), TileKind::Switch),
        t(TileId::Hotspot, '\u{E704}', tr("Mobile hotspot"), switch(st.hotspot), TileKind::Switch),
        t(TileId::Nearby, '\u{E72D}', tr("Nearby sharing"), switch(st.nearby), TileKind::Switch),
        t(TileId::Cast, '\u{EC15}', tr("Cast"), TileState::Off, TileKind::Open(true)),
        t(TileId::Project, '\u{EBC6}', tr("Project"), TileState::Off, TileKind::Open(true)),
        t(TileId::Mic, if st.mic_muted == Some(true) { '\u{EC54}' } else { '\u{E720}' }, tr("Microphone"), mic, TileKind::Switch),
    ]
}

/// What this PC doesn't have goes to the end; the rest keeps its order.
pub(crate) fn present_first(mut all: Vec<TileSpec>) -> Vec<TileSpec> {
    all.sort_by_key(|t| t.state == TileState::Missing);
    all
}

/// Request against the last observed hardware state, without painting it as
/// completed. Only a newer accepted Windows snapshot can change the tile.
pub(crate) fn requested_toggle(st: &ControlsState, id: TileId) -> Option<ControlAction> {
    Some(match id {
        TileId::Wifi => ControlAction::Wifi(!st.wifi?),
        TileId::Bluetooth => ControlAction::Bluetooth(!st.bluetooth?),
        TileId::Airplane => ControlAction::Airplane(!st.airplane?),
        TileId::NightLight => ControlAction::NightLight(!st.night_light?),
        TileId::Hotspot => ControlAction::Hotspot(!st.hotspot?),
        TileId::Nearby => ControlAction::Nearby(!st.nearby?),
        TileId::EnergySaver => ControlAction::EnergySaver(!st.energy_saver?),
        TileId::Mic => ControlAction::MicMute(!st.mic_muted?),
        TileId::LiveCaptions => ControlAction::LiveCaptions(!st.live_captions?),
        _ => return None,
    })
}

/// The service call for flipping a tile, and the new value to show.
pub(crate) fn flip(st: &mut ControlsState, id: TileId) -> Option<ControlAction> {
    fn toggle(v: &mut Option<bool>) -> Option<bool> {
        let on = !(*v)?;
        *v = Some(on);
        Some(on)
    }
    Some(match id {
        TileId::Wifi => ControlAction::Wifi(toggle(&mut st.wifi)?),
        TileId::Bluetooth => ControlAction::Bluetooth(toggle(&mut st.bluetooth)?),
        TileId::Airplane => ControlAction::Airplane(toggle(&mut st.airplane)?),
        TileId::NightLight => ControlAction::NightLight(toggle(&mut st.night_light)?),
        TileId::Hotspot => ControlAction::Hotspot(toggle(&mut st.hotspot)?),
        TileId::Nearby => ControlAction::Nearby(toggle(&mut st.nearby)?),
        TileId::EnergySaver => ControlAction::EnergySaver(toggle(&mut st.energy_saver)?),
        TileId::Mic => ControlAction::MicMute(toggle(&mut st.mic_muted)?),
        TileId::LiveCaptions => ControlAction::LiveCaptions(toggle(&mut st.live_captions)?),
        TileId::Accessibility | TileId::Cast | TileId::Project => return None,
    })
}

pub(crate) fn percent(v: f32) -> String {
    format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as i32)
}

pub(crate) fn volume_glyph(level: f32, muted: bool) -> char {
    if muted || level <= 0.0 {
        return GLYPH_MUTE;
    }
    GLYPH_VOLUME[((level * 3.0).ceil() as usize).min(3)]
}

pub(crate) fn battery_glyph(pct: u8, charging: bool) -> char {
    let tenth = ((f32::from(pct) / 10.0).round() as u32).min(10);
    let pick = |base: u32| char::from_u32(base + tenth).unwrap_or(GLYPH_BATTERY_FULL);
    match (charging, tenth) {
        (false, 10) => GLYPH_BATTERY_FULL,
        (false, _) => pick(GLYPH_BATTERY_0),
        (true, 10) => GLYPH_CHARGING_FULL,
        (true, 9) => GLYPH_CHARGING_9,
        (true, _) => pick(GLYPH_CHARGING_0),
    }
}

/// The battery icon's colour: green while it charges, else the text's.
pub(crate) fn battery_color(charging: bool, theme: &Theme) -> Rgba {
    let Rgba(r, g, b, _) = theme.text;
    // Dark text means a light theme.
    let on_light = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b) < 128.0;
    match (charging, on_light) {
        (false, _) => theme.text,
        (true, false) => CHARGING,
        (true, true) => CHARGING_ON_LIGHT,
    }
}

pub(crate) fn pages(n: usize) -> usize {
    n.div_ceil(TILES_PER_PAGE).max(1)
}
