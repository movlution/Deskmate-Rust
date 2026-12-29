//! Windows UI Automation for the drawn Settings controls. COM callbacks see a
//! snapshot, never the live UI or its Rust references. Actions are queued onto
//! the window's thread and checked against the current controls before use.

#![allow(non_snake_case, non_upper_case_globals)]

use super::*;
use std::sync::{Arc, Mutex, Weak};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{BOOL, Error, HRESULT, IUnknown, IUnknownImpl, implement};

pub(super) const ACT: u32 = WM_APP + 74;
pub(super) const NOTIFY: u32 = WM_APP + 75;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_view(theme: &str) -> View {
        let pages = pages();
        let page = pages.iter().position(|p| p.title == "Appearance").unwrap();
        let cfg = config::parse(&format!("theme = \"{theme}\"\n")).unwrap();
        View { notice: None, pages, page, cfg, scroll: 0.0, nav_scroll: 0.0,
            measured: Default::default(), drag: None, provider: 0, ptr: Pointer::default(), size: (700.0, 540.0) }
    }

    #[test]
    fn same_value_theme_switch_retires_old_providers_and_pending_actions() {
        let mut view = fixture_view("balatro");
        let index = view.pages[view.page].rows.iter().position(|r|
            matches!(r.control, Control::Slider { table: "island", key: "collapsed_w", .. })).unwrap();
        let r = RectF { x: 280.0, y: TOP + 10.0, w: 150.0, h: 30.0 };
        let slider = Hit::Slider(index, r);
        let access = Access::new(HWND::default());
        let controls = [(r, slider)];
        access.sync(&view, 1.25, &controls, None);
        let old = access.0.lock().unwrap().elements[0].id;
        let provider: IRawElementProviderSimple = Provider { snapshot: Arc::downgrade(&access.0), id: old }.into();
        assert!(access.0.lock().unwrap().name.contains("Balatro"));
        assert!(access.0.lock().unwrap().elements[0].name.contains("Balatro"));
        access.sync(&view, 1.25, &controls, None);
        assert_eq!(access.0.lock().unwrap().elements[0].id, old);
        access.0.lock().unwrap().pending.push((old, Action::Slide(230.0)));
        let delayed = access.drain();
        access.0.lock().unwrap().pending.push((old, Action::Slide(240.0)));
        let was = view.cfg.island.collapsed_w;
        view.cfg.select_preview_theme("light");
        assert_eq!(view.cfg.island.collapsed_w, was);
        access.sync(&view, 1.25, &controls, None);
        assert!(access.drain().is_empty());
        assert!(delayed.iter().all(|(id, _)| access.hit(*id).is_none()));
        assert!(access.hit(old).is_none());
        assert_eq!(unsafe { provider.GetPropertyValue(UIA_NamePropertyId) }.unwrap_err().code(), gone().code());
        assert!(access.0.lock().unwrap().elements[0].name.contains(&view::theme_name("light")));
        assert_ne!(access.0.lock().unwrap().elements[0].id, old);
    }

    #[test]
    fn dormant_rows_are_readable_information_not_an_action_target() {
        let view = fixture_view("balatro");
        let index = view.pages[view.page].rows.iter().position(|r|
            matches!(r.control, Control::Slider { table: "island", key: "top_offset", .. })).unwrap();
        assert!(!view.pages[view.page].rows[index].control.available(&view.cfg));
        let r = RectF { x: 280.0, y: TOP + 10.0, w: 220.0, h: 54.0 };
        let access = Access::new(HWND::default());
        access.sync(&view, 1.25, &[(r, Hit::Unavailable(index))], None);
        let (id, name) = { let s = access.0.lock().unwrap(); (s.elements[0].id, s.elements[0].name.clone()) };
        assert!(name.contains(tr("Not available")));
        assert!(name.contains(tr("Floating shape only")));
        assert!(access.hit(id).is_none());
        let p: IRawElementProviderSimple = Provider { snapshot: Arc::downgrade(&access.0), id }.into();
        assert!(!bool::try_from(&unsafe { p.GetPropertyValue(UIA_IsEnabledPropertyId) }.unwrap()).unwrap());
        assert_eq!(i32::try_from(&unsafe { p.GetPropertyValue(UIA_ControlTypePropertyId) }.unwrap()).unwrap(), UIA_TextControlTypeId.0);
    }

    #[test]
    fn settings_automation_exposes_toggle_and_rejects_stale_controls() {
        let access = Access::new(HWND::default());
        let toggle = Hit::Toggle("general", "start_with_windows", false);
        access.0.lock().unwrap().elements.push(Element { id: 1, hit: toggle, name: "Start with Windows".into(), kind: Kind::Toggle(true), rect: None, enabled: true });
        let root: IRawElementProviderFragment = access.root().cast().unwrap();
        let toggle: IRawElementProviderSimple = unsafe { root.Navigate(NavigateDirection_FirstChild) }.unwrap().cast().unwrap();
        assert_eq!(i32::try_from(&unsafe { toggle.GetPropertyValue(UIA_ControlTypePropertyId) }.unwrap()).unwrap(), UIA_CheckBoxControlTypeId.0);
        assert!(bool::try_from(&unsafe { toggle.GetPropertyValue(UIA_IsOffscreenPropertyId) }.unwrap()).unwrap());
        let pattern: IToggleProvider = unsafe { toggle.GetPatternProvider(UIA_TogglePatternId) }.unwrap().cast().unwrap();
        assert_eq!(unsafe { pattern.ToggleState() }.unwrap(), ToggleState_On);
        drop(access);
        assert_eq!(unsafe { pattern.ToggleState() }.unwrap_err().code(), gone().code());
    }
}
const ROOT: i32 = 0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Action {
    Focus,
    Activate,
    Slide(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Information,
    Button { selected: bool },
    Toggle(bool),
    Slider { value: f32, min: f32, max: f32, step: f32 },
}

#[derive(Clone)]
struct Element {
    id: i32,
    hit: Hit,
    name: String,
    kind: Kind,
    rect: Option<RectF>,
    enabled: bool,
}

struct Snapshot {
    hwnd: isize,
    scale: f32,
    size: (f32, f32),
    next_id: i32,
    name: String,
    profile: String,
    page: Option<usize>,
    elements: Vec<Element>,
    focus: Option<i32>,
    notify_focus: bool,
    notify_structure: bool,
    values: Vec<(i32, Kind, Kind)>,
    pending: Vec<(i32, Action)>,
}

pub(super) struct Access(Arc<Mutex<Snapshot>>);

impl Access {
    pub(super) fn new(hwnd: HWND) -> Self {
        Self(Arc::new(Mutex::new(Snapshot {
            hwnd: hwnd.0 as isize,
            scale: 1.0,
            size: (0.0, 0.0),
            next_id: 1,
            name: String::new(),
            profile: String::new(),
            page: None,
            elements: Vec::new(),
            focus: None,
            notify_focus: false,
            notify_structure: false,
            values: Vec::new(),
            pending: Vec::new(),
        })))
    }

    pub(super) fn root(&self) -> IRawElementProviderSimple {
        Provider { snapshot: Arc::downgrade(&self.0), id: ROOT }.into()
    }

    pub(super) fn sync(&self, view: &View, scale: f32, controls: &[(RectF, Hit)], focus: Option<&Hit>) {
        let clients = unsafe { UiaClientsAreListening() }.as_bool();
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut old = std::mem::take(&mut s.elements);
        let old_ids: Vec<_> = old.iter().map(|e| e.id).collect();
        let profile = view.cfg.theme_profile_id();
        if s.profile != profile || s.page != Some(view.page) {
            // A provider ID belongs to the exact profile/page it displayed.
            // A UIA callback may already have posted ACT, so clear both
            // retired identities and pending actions, even for equal values.
            old.clear();
            s.pending.clear();
            s.values.clear();
            s.profile = profile.to_owned();
            s.page = Some(view.page);
        }
        s.scale = scale;
        s.size = view.size;
        let theme = view::theme_name(profile);
        let page_scoped = view.pages[view.page].rows.iter().any(|r| r.control.theme_scoped());
        s.name = if page_scoped { format!("{} · {}: {}", view.window_name(), tr("Theme"), theme) } else { view.window_name() };
        let previous_focus = s.focus.take();
        for (r, hit) in controls {
            let (mut name, kind, enabled) = describe(view, hit);
            if hit_theme_scoped(view, hit) {
                name = format!("{name} · {}: {theme}", tr("This theme"));
            }
            let id = if let Some(i) = old.iter().position(|e| e.name == name && e.hit.same_control(hit)) {
                let element = old.swap_remove(i);
                if clients && element.kind != kind {
                    if let Some((_, _, new)) = s.values.iter_mut().find(|(id, _, _)| *id == element.id) {
                        *new = kind;
                    } else if s.values.len() < 64 {
                        s.values.push((element.id, element.kind, kind));
                    }
                }
                element.id
            } else {
                let id = s.next_id;
                s.next_id = s.next_id.checked_add(1).unwrap_or(1);
                id
            };
            if enabled && focus.is_some_and(|f| f.same_control(hit)) {
                s.focus = Some(id);
            }
            s.elements.push(Element { id, hit: hit.clone(), name, kind, rect: view.clip_hit(*r, hit), enabled });
        }
        s.notify_focus |= s.focus != previous_focus;
        s.notify_structure |= !s.elements.iter().map(|e| e.id).eq(old_ids);
        let notify = s.notify_focus || s.notify_structure || !s.values.is_empty();
        let hwnd = s.hwnd;
        drop(s);
        if notify && clients {
            let _ = unsafe { PostMessageW(Some(hwnd_from(hwnd)), NOTIFY, WPARAM(0), LPARAM(0)) };
        }
    }

    pub(super) fn drain(&self) -> Vec<(i32, Action)> {
        std::mem::take(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()).pending)
    }

    /// Removal is indexed by row, not by feed ID. Invalidate all old removal
    /// references so a queued repeat can't remove whatever moved into that row.
    pub(super) fn forget_calendar_removals(&self) {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        s.elements.retain(|e| !matches!(e.hit, Hit::Cal(CalHit::Remove(_))));
        s.notify_structure = true;
    }

    pub(super) fn hit(&self, id: i32) -> Option<Hit> {
        self.0.lock().ok()?.elements.iter().find(|e| e.id == id && e.enabled).map(|e| e.hit.clone())
    }

    pub(super) fn notifications(&self) -> Notifications {
        let mut s = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let focus = std::mem::take(&mut s.notify_focus).then_some(s.focus.unwrap_or(ROOT));
        let structure = std::mem::take(&mut s.notify_structure);
        let provider = |id| Provider { snapshot: Arc::downgrade(&self.0), id }.into();
        let values = std::mem::take(&mut s.values)
            .into_iter()
            .filter(|(id, old, new)| old != new && s.elements.iter().any(|e| e.id == *id))
            .map(|(id, old, new)| (provider(id), old, new))
            .collect();
        Notifications { focus: focus.map(provider), structure: structure.then(|| self.root()), values }
    }
}

pub(super) struct Notifications {
    focus: Option<IRawElementProviderSimple>,
    structure: Option<IRawElementProviderSimple>,
    values: Vec<(IRawElementProviderSimple, Kind, Kind)>,
}

impl Notifications {
    /// Called after the WndProc releases its mutable borrow of the window.
    pub(super) fn emit(self) {
        if let Some(root) = self.structure {
            let _ = unsafe { UiaRaiseStructureChangedEvent(&root, StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0) };
        }
        if let Some(element) = self.focus {
            let _ = unsafe { UiaRaiseAutomationEvent(&element, UIA_AutomationFocusChangedEventId) };
        }
        for (element, old, new) in self.values {
            let (property, old, new) = match (old, new) {
                (Kind::Toggle(a), Kind::Toggle(b)) => (UIA_ToggleToggleStatePropertyId, VARIANT::from(i32::from(a)), VARIANT::from(i32::from(b))),
                (Kind::Slider { value: a, .. }, Kind::Slider { value: b, .. }) if a != b => {
                    (UIA_RangeValueValuePropertyId, VARIANT::from(f64::from(a)), VARIANT::from(f64::from(b)))
                }
                (Kind::Button { selected: a }, Kind::Button { selected: b }) => {
                    (UIA_ItemStatusPropertyId, VARIANT::from(if a { "Selected" } else { "" }), VARIANT::from(if b { "Selected" } else { "" }))
                }
                _ => continue,
            };
            let _ = unsafe { UiaRaiseAutomationPropertyChangedEvent(&element, property, &old, &new) };
        }
    }
}

type Description = (String, Kind, bool);

fn hit_theme_scoped(v: &View, hit: &Hit) -> bool {
    match hit {
        Hit::Toggle(table, key, _) | Hit::Choice(table, key, _) => Config::is_theme_visual_key(table, key),
        Hit::Slider(i, _) | Hit::Unavailable(i) => v.pages[v.page].rows.get(*i).is_some_and(|r| r.control.theme_scoped()),
        _ => false,
    }
}

fn describe(v: &View, hit: &Hit) -> Description {
    use Hit::*;
    let rows = &v.pages[v.page].rows;
    let panel = |name: &'static str| crate::panels::PanelId::from_config_name(name).map_or(name, |id| tr(id.title()));
    let button = |label: &str| (label.to_owned(), Kind::Button { selected: false }, true);
    let choice = |label: String, selected| (label, Kind::Button { selected }, true);
    match hit {
        Nav(i) => choice(tr(v.pages[*i].title).to_owned(), v.page == *i),
        Toggle(table, key, next) => {
            let label = rows.iter().find(|r| matches!(r.control, Control::Toggle { table: t, key: k, .. } if (t, k) == (*table, *key))).map_or(*key, |r| tr(r.label));
            (label.to_owned(), Kind::Toggle(!next), true)
        }
        Choice(table, key, value) => {
            if let Some((label, options, current)) = rows.iter().find_map(|r| match r.control {
                Control::Choice { table: t, key: k, options, get } if (t, k) == (*table, *key) => Some((tr(r.label), options, get(&v.cfg))),
                _ => None,
            }) {
                let option = options.iter().find(|(k, _)| k == value).map_or(*value, |(_, label)| tr(label));
                return choice(format!("{label}: {option}"), current == *value);
            }
            choice((*value).to_owned(), false)
        }
        Panel(name, next) => (panel(name).to_owned(), Kind::Toggle(!next), *next || v.cfg.panels.len() > 1),
        MoveTab(name, by) => button(&format!("{}: {}", panel(name), if *by < 0 { tr("Move up") } else { tr("Move down") })),
        Slider(i, _) => {
            let (_, _, min, max, step, value) = v.slider_info(*i).unwrap_or(("", "", 0., 1., 1., 0.));
            (tr(rows[*i].label).to_owned(), Kind::Slider { value, min, max, step }, true)
        }
        Unavailable(i) => {
            let row = &rows[*i];
            let why = v.row_description(row);
            (format!("{} · {} · {why}", tr(row.label), tr("Not available")), Kind::Information, false)
        }
        Theme(theme) => choice(view::theme_name(theme), v.cfg.theme_profile_id() == theme),
        Language(code) => {
            choice(languages().into_iter().find(|(k, _)| k == code).map_or(*code, |(_, label)| tr(label)).to_owned(), chosen_language(&v.cfg.general.language) == *code)
        }
        Unmute(name) => button(&format!("{}: {name}", tr("Unmute"))),
        OpenData => button(tr("Open data folder")),
        OpenConfig => button(tr("Open config file")),
        Project => button(tr("Project page")),
        CheckUpdate => button(tr("Check for updates")),
        InstallUpdate => button(tr("Install update")),
        Uninstall => button(tr("Uninstall")),
        Cal(CalHit::Provider(i)) => choice(PROVIDERS[*i].name.to_owned(), v.provider == *i),
        Cal(CalHit::Open(i)) => button(&format!("{}: {}", tr("Open settings"), PROVIDERS[*i].name)),
        Cal(CalHit::Paste) => button(tr("Paste link")),
        Cal(CalHit::Remove(i)) => button(&format!("{} {}", tr("Remove calendar"), i + 1)),
    }
}

fn hwnd_from(hwnd: isize) -> HWND {
    HWND(hwnd as *mut _)
}

fn gone() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

/// windows-rs initializes the interface out-parameter to null on the Err path.
/// Error::empty carries S_OK, the UIA contract for an absent optional result.
fn absent<T>() -> Result<T> {
    Err(Error::empty())
}

fn rect_on_screen(s: &Snapshot, rect: RectF) -> UiaRect {
    let mut pt = POINT::default();
    if !unsafe { ClientToScreen(hwnd_from(s.hwnd), &mut pt) }.as_bool() {
        return UiaRect::default();
    }
    let scale = f64::from(s.scale);
    UiaRect {
        left: f64::from(pt.x) + f64::from(rect.x) * scale,
        top: f64::from(pt.y) + f64::from(rect.y) * scale,
        width: f64::from(rect.w) * scale,
        height: f64::from(rect.h) * scale,
    }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot, IInvokeProvider, IToggleProvider, IRangeValueProvider)]
struct Provider {
    snapshot: Weak<Mutex<Snapshot>>,
    id: i32,
}

impl Provider {
    fn with<T>(&self, use_state: impl FnOnce(&Snapshot, Option<&Element>) -> Result<T>) -> Result<T> {
        let state = self.snapshot.upgrade().ok_or_else(gone)?;
        let state = state.lock().map_err(|_| gone())?;
        let current = if self.id == ROOT { None } else { Some(state.elements.iter().find(|e| e.id == self.id).ok_or_else(gone)?) };
        use_state(&state, current)
    }

    fn other(&self, id: i32) -> Provider {
        Provider { snapshot: self.snapshot.clone(), id }
    }

    fn command(&self, action: Action) -> Result<()> {
        let s = self.snapshot.upgrade().ok_or_else(gone)?;
        let mut s = s.lock().map_err(|_| gone())?;
        let e = s.elements.iter().find(|e| e.id == self.id && e.enabled).ok_or_else(gone)?;
        if let Action::Slide(v) = action {
            let Kind::Slider { min, max, .. } = e.kind else { return Err(E_NOTIMPL.into()) };
            if !v.is_finite() || v < min || v > max {
                return Err(E_INVALIDARG.into());
            }
        }
        if s.pending.len() >= 32 {
            return Err(E_OUTOFMEMORY.into());
        }
        // Message carries no control/command data; only the COM queue does.
        unsafe {
            PostMessageW(Some(hwnd_from(s.hwnd)), ACT, WPARAM(0), LPARAM(0))?;
        }
        s.pending.push((self.id, action));
        Ok(())
    }
}

impl IRawElementProviderSimple_Impl for Provider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> Result<IUnknown> {
        let this = self.as_interface::<IRawElementProviderSimple>();
        self.with(|_, e| match (e.map(|e| e.kind), patternid) {
            (Some(Kind::Button { .. }), UIA_InvokePatternId) => this.cast::<IInvokeProvider>()?.cast(),
            (Some(Kind::Toggle(_)), UIA_TogglePatternId) => this.cast::<IToggleProvider>()?.cast(),
            (Some(Kind::Slider { .. }), UIA_RangeValuePatternId) => this.cast::<IRangeValueProvider>()?.cast(),
            _ => absent(),
        })
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> Result<VARIANT> {
        self.with(|s, e| {
            Ok(match propertyid {
                UIA_NamePropertyId => VARIANT::from(e.map_or(s.name.as_str(), |e| &e.name)),
                UIA_ControlTypePropertyId => VARIANT::from(match e.map(|e| e.kind) {
                    Some(Kind::Toggle(_)) => UIA_CheckBoxControlTypeId.0,
                    Some(Kind::Slider { .. }) => UIA_SliderControlTypeId.0,
                    Some(Kind::Button { .. }) => UIA_ButtonControlTypeId.0,
                    Some(Kind::Information) => UIA_TextControlTypeId.0,
                    None => UIA_PaneControlTypeId.0,
                }),
                UIA_IsEnabledPropertyId => VARIANT::from(e.is_none_or(|e| e.enabled)),
                UIA_IsKeyboardFocusablePropertyId => VARIANT::from(e.is_some_and(|e| e.enabled)),
                UIA_HasKeyboardFocusPropertyId => VARIANT::from(s.focus == Some(self.id)),
                UIA_IsOffscreenPropertyId => VARIANT::from(e.is_some_and(|e| e.rect.is_none())),
                UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
                UIA_ItemStatusPropertyId if e.is_some_and(|e| matches!(e.kind, Kind::Button { selected: true })) => VARIANT::from("Selected"),
                _ => VARIANT::default(),
            })
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        if self.id != ROOT {
            return absent();
        }
        let hwnd = self.with(|s, _| Ok(hwnd_from(s.hwnd)))?;
        unsafe { UiaHostProviderFromHwnd(hwnd) }
    }
}

impl IRawElementProviderFragment_Impl for Provider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        self.with(|s, e| {
            let index = e.and_then(|e| s.elements.iter().position(|n| n.id == e.id));
            let id = match (index, direction) {
                (None, NavigateDirection_FirstChild) => s.elements.first().map(|n| n.id),
                (None, NavigateDirection_LastChild) => s.elements.last().map(|n| n.id),
                (Some(_), NavigateDirection_Parent) => Some(ROOT),
                (Some(i), NavigateDirection_NextSibling) => s.elements.get(i + 1).map(|n| n.id),
                (Some(i), NavigateDirection_PreviousSibling) => i.checked_sub(1).map(|i| s.elements[i].id),
                _ => None,
            };
            id.map_or_else(absent, |id| Ok(self.other(id).into()))
        })
    }

    fn GetRuntimeId(&self) -> Result<*mut SAFEARRAY> {
        if self.id == ROOT {
            return Ok(std::ptr::null_mut());
        }
        self.with(|_, _| unsafe {
            let array = SafeArrayCreateVector(VT_I4, 0, 2);
            if array.is_null() {
                return Err(E_OUTOFMEMORY.into());
            }
            for (i, id) in [UiaAppendRuntimeId as i32, self.id].into_iter().enumerate() {
                if let Err(e) = SafeArrayPutElement(array, &(i as i32), (&id as *const i32).cast()) {
                    let _ = SafeArrayDestroy(array);
                    return Err(e);
                }
            }
            Ok(array)
        })
    }

    fn BoundingRectangle(&self) -> Result<UiaRect> {
        self.with(|s, e| {
            let rect = e.map_or(Some(RectF { x: 0., y: 0., w: s.size.0, h: s.size.1 }), |e| e.rect);
            Ok(rect.map_or_else(UiaRect::default, |r| rect_on_screen(s, r)))
        })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        if self.id == ROOT {
            return Ok(());
        }
        self.command(Action::Focus)
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        self.with(|_, _| Ok(self.other(ROOT).into()))
    }
}

impl IRawElementProviderFragmentRoot_Impl for Provider_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        self.with(|s, _| {
            let origin = rect_on_screen(s, RectF::default());
            let (x, y) = (((x - origin.left) / f64::from(s.scale)) as f32, ((y - origin.top) / f64::from(s.scale)) as f32);
            if x < 0. || y < 0. || x >= s.size.0 || y >= s.size.1 {
                return absent();
            }
            let id = s.elements.iter().rev().find(|e| e.rect.is_some_and(|r| r.contains(x, y))).map_or(ROOT, |e| e.id);
            Ok(self.other(id).into())
        })
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        self.with(|s, _| s.focus.map_or_else(absent, |id| Ok(self.other(id).into())))
    }
}

impl IInvokeProvider_Impl for Provider_Impl {
    fn Invoke(&self) -> Result<()> {
        self.command(Action::Activate)
    }
}

impl IToggleProvider_Impl for Provider_Impl {
    fn Toggle(&self) -> Result<()> {
        self.command(Action::Activate)
    }

    fn ToggleState(&self) -> Result<ToggleState> {
        self.with(|_, e| match e.map(|e| e.kind) {
            Some(Kind::Toggle(on)) => Ok(if on { ToggleState_On } else { ToggleState_Off }),
            _ => Err(E_NOTIMPL.into()),
        })
    }
}

impl IRangeValueProvider_Impl for Provider_Impl {
    fn SetValue(&self, val: f64) -> Result<()> {
        self.command(Action::Slide(val as f32))
    }
    fn Value(&self) -> Result<f64> {
        self.range(|value, _, _, _| value)
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(BOOL(0))
    }
    fn Maximum(&self) -> Result<f64> {
        self.range(|_, _, max, _| max)
    }
    fn Minimum(&self) -> Result<f64> {
        self.range(|_, min, _, _| min)
    }
    fn LargeChange(&self) -> Result<f64> {
        self.range(|_, min, max, step| (step * 10.).min(max - min))
    }
    fn SmallChange(&self) -> Result<f64> {
        self.range(|_, _, _, step| step)
    }
}

impl Provider {
    fn range(&self, get: impl FnOnce(f32, f32, f32, f32) -> f32) -> Result<f64> {
        self.with(|_, e| match e.map(|e| e.kind) {
            Some(Kind::Slider { value, min, max, step }) => Ok(f64::from(get(value, min, max, step))),
            _ => Err(E_NOTIMPL.into()),
        })
    }
}
