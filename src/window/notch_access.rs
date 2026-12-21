//! B06: a UI Automation tree for the notch's drawn controls. Only public
//! labels, screen bounds and opaque IDs cross the COM boundary. Real actions
//! remain on the UI thread, and every queued request is rechecked there.

#![allow(non_snake_case, non_upper_case_globals)]
use std::cell::RefCell;
use std::sync::{Arc, Mutex, Weak};
use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{BOOL, Error, HRESULT, Interface, IUnknown, IUnknownImpl, Result, implement};

use crate::layout::RectI;
use crate::ui::hit::Action;

pub const ACT: u32 = WM_APP + 76;
pub const NOTIFY: u32 = WM_APP + 77;
const ROOT: i32 = 0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Role {
    Button,
    Tab { selected: bool },
    Edit,
    Range(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Invoke,
    Focus,
    SetValue(f64),
}

pub struct Control {
    pub action: Action,
    pub name: String,
    pub rect: RectI,
    pub role: Role,
}

#[derive(Clone)]
struct Item {
    id: i32,
    name: String,
    rect: RectI,
    role: Role,
}

struct State {
    hwnd: isize,
    bounds: Option<RectI>,
    items: Vec<Item>,
    focus: Option<i32>,
    pending: Vec<(i32, Input)>,
    focus_changed: bool,
    tree_changed: bool,
    values: Vec<(i32, f64, f64)>,
}

thread_local! {
    static HOST: RefCell<Weak<Mutex<State>>> = const { RefCell::new(Weak::new()) };
}

pub struct Access {
    shared: Arc<Mutex<State>>,
    // Never shared with the provider. Actions can contain user text or paths.
    targets: Vec<(i32, Action)>,
    next: i32,
}

impl Access {
    pub fn new(hwnd: HWND) -> Self {
        let shared = Arc::new(Mutex::new(State {
            hwnd: hwnd.0 as isize,
            bounds: None,
            items: Vec::new(),
            focus: None,
            pending: Vec::new(),
            focus_changed: false,
            tree_changed: false,
            values: Vec::new(),
        }));
        HOST.with(|slot| *slot.borrow_mut() = Arc::downgrade(&shared));
        Self { shared, targets: Vec::new(), next: 1 }
    }

    /// Call before operations that can change the meaning of an index-based hit.
    /// A client holding an old provider cannot act on the replacement.
    pub fn invalidate(&mut self) {
        self.targets.clear();
    }

    pub fn sync(&mut self, bounds: Option<RectI>, controls: Vec<Control>, focus: Option<&Action>) {
        let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let old_items = std::mem::take(&mut s.items);
        let old_targets = std::mem::take(&mut self.targets);
        let mut used = vec![false; old_targets.len()];
        let before = s.focus.take();
        let mut tree_changed = old_items.len() != controls.len() || s.bounds.is_some() != bounds.is_some();
        s.bounds = bounds;
        for (at, control) in controls.into_iter().enumerate() {
            let id = if let Some(i) = old_targets.iter().enumerate().position(|(i, (_, action))| !used[i] && action == &control.action) {
                let (id, _) = &old_targets[i];
                used[i] = true;
                if let Some(old) = old_items.get(i) {
                    if let (Role::Range(a), Role::Range(b)) = (old.role, control.role)
                        && (a - b).abs() > 0.01
                    {
                        if let Some((_, _, last)) = s.values.iter_mut().find(|(token, _, _)| token == id) {
                            *last = b;
                        } else if s.values.len() < 32 {
                            s.values.push((*id, a, b));
                        }
                    }
                }
                *id
            } else {
                let id = self.next;
                self.next = self.next.checked_add(1).unwrap_or(1);
                id
            };
            tree_changed |= old_items
                .get(at)
                .is_none_or(|old| old.id != id || old.name != control.name || matches!((old.role, control.role), (Role::Tab { selected: a }, Role::Tab { selected: b }) if a != b));
            if focus.is_some_and(|f| f == &control.action) {
                s.focus = Some(id);
            }
            self.targets.push((id, control.action));
            s.items.push(Item { id, name: control.name, rect: control.rect, role: control.role });
        }
        s.focus_changed |= before != s.focus && s.focus.is_some();
        s.tree_changed |= tree_changed;
        let changed = s.focus_changed || s.tree_changed || !s.values.is_empty();
        let hwnd = to_hwnd(s.hwnd);
        drop(s);
        if changed && !hwnd.is_invalid() && unsafe { UiaClientsAreListening() }.as_bool() {
            let _ = unsafe { PostMessageW(Some(hwnd), NOTIFY, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn take(&self) -> Vec<(i32, Input)> {
        std::mem::take(&mut self.shared.lock().unwrap_or_else(|e| e.into_inner()).pending)
    }

    pub fn current(&self, id: i32) -> Option<Action> {
        self.targets.iter().find(|(i, _)| *i == id).map(|(_, action)| action.clone())
    }
}

fn to_hwnd(hwnd: isize) -> HWND {
    HWND(hwnd as *mut _)
}

fn provider(shared: &Arc<Mutex<State>>, id: i32) -> IRawElementProviderSimple {
    Provider { state: Arc::downgrade(shared), id }.into()
}

fn shared_for(hwnd: HWND) -> Option<Arc<Mutex<State>>> {
    let shared = HOST.with(|slot| slot.borrow().upgrade())?;
    let is_host = shared.lock().ok()?.hwnd == hwnd.0 as isize;
    is_host.then_some(shared)
}

pub fn get_object(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    if lparam.0 as i32 != UiaRootObjectId {
        return None;
    }
    let shared = shared_for(hwnd)?;
    Some(unsafe { UiaReturnRawElementProvider(hwnd, wparam, lparam, &provider(&shared, ROOT)) })
}

/// Calling out to UI Automation can reenter the wndproc, so never hold the
/// state mutex or a borrow of App during these calls.
pub fn notify(hwnd: HWND) {
    let Some(shared) = shared_for(hwnd) else { return };
    let (tree, focus, values) = {
        let Ok(mut s) = shared.lock() else { return };
        let tree = std::mem::take(&mut s.tree_changed);
        let focus = if std::mem::take(&mut s.focus_changed) { s.focus } else { None };
        let values = std::mem::take(&mut s.values).into_iter().filter(|(id, _, _)| s.items.iter().any(|item| item.id == *id)).collect::<Vec<_>>();
        (tree, focus, values)
    };
    if tree {
        let _ = unsafe { UiaRaiseStructureChangedEvent(&provider(&shared, ROOT), StructureChangeType_ChildrenInvalidated, std::ptr::null_mut(), 0) };
    }
    if let Some(id) = focus {
        let _ = unsafe { UiaRaiseAutomationEvent(&provider(&shared, id), UIA_AutomationFocusChangedEventId) };
    }
    for (id, a, b) in values {
        let _ = unsafe { UiaRaiseAutomationPropertyChangedEvent(&provider(&shared, id), UIA_RangeValueValuePropertyId, &VARIANT::from(a), &VARIANT::from(b)) };
    }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot, IInvokeProvider, IRangeValueProvider)]
struct Provider {
    state: Weak<Mutex<State>>,
    id: i32,
}

fn gone() -> Error {
    Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32))
}

// windows-rs zeros an optional interface out-param on this path. Empty is
// S_OK: the COM convention for not having this sibling or pattern.
fn absent<T>() -> Result<T> {
    Err(Error::empty())
}

impl Provider {
    fn with<T>(&self, f: impl FnOnce(&State, Option<&Item>) -> Result<T>) -> Result<T> {
        let shared = self.state.upgrade().ok_or_else(gone)?;
        let s = shared.lock().map_err(|_| gone())?;
        let item = if self.id == ROOT { None } else { Some(s.items.iter().find(|item| item.id == self.id).ok_or_else(gone)?) };
        f(&s, item)
    }

    fn other(&self, id: i32) -> Provider {
        Provider { state: self.state.clone(), id }
    }

    fn queue(&self, input: Input) -> Result<()> {
        let shared = self.state.upgrade().ok_or_else(gone)?;
        let mut s = shared.lock().map_err(|_| gone())?;
        let item = s.items.iter().find(|item| item.id == self.id).ok_or_else(gone)?;
        if input == Input::Invoke && matches!(item.role, Role::Range(_)) {
            return Err(E_NOTIMPL.into());
        }
        if let Input::SetValue(v) = input {
            if !matches!(item.role, Role::Range(_)) {
                return Err(E_NOTIMPL.into());
            }
            if !v.is_finite() || !(0.0..=100.0).contains(&v) {
                return Err(E_INVALIDARG.into());
            }
        }
        if s.pending.len() >= 16 {
            return Err(E_OUTOFMEMORY.into());
        }
        // Only the queue carries data, not Window message arguments.
        unsafe {
            PostMessageW(Some(to_hwnd(s.hwnd)), ACT, WPARAM(0), LPARAM(0))?;
        }
        s.pending.push((self.id, input));
        Ok(())
    }
}

impl IRawElementProviderSimple_Impl for Provider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, patternid: UIA_PATTERN_ID) -> Result<IUnknown> {
        let this = self.as_interface::<IRawElementProviderSimple>();
        self.with(|_, item| match (item.map(|i| i.role), patternid) {
            (Some(Role::Range(_)), UIA_RangeValuePatternId) => this.cast::<IRangeValueProvider>()?.cast(),
            (Some(Role::Button | Role::Edit | Role::Tab { .. }), UIA_InvokePatternId) => this.cast::<IInvokeProvider>()?.cast(),
            _ => absent(),
        })
    }

    fn GetPropertyValue(&self, propertyid: UIA_PROPERTY_ID) -> Result<VARIANT> {
        self.with(|s, item| {
            Ok(match propertyid {
                UIA_NamePropertyId => VARIANT::from(item.map_or("Deskmate", |i| i.name.as_str())),
                UIA_ControlTypePropertyId => VARIANT::from(match item.map(|i| i.role) {
                    // A selector or an editor launcher is exposed as an invokable
                    // button unless it implements the full Selection/Text pattern.
                    // Editor contents are not part of the generic navigation tree.
                    Some(Role::Edit | Role::Tab { .. }) => UIA_ButtonControlTypeId.0,
                    Some(Role::Range(_)) => UIA_SliderControlTypeId.0,
                    Some(Role::Button) => UIA_ButtonControlTypeId.0,
                    None => UIA_PaneControlTypeId.0,
                }),
                UIA_IsEnabledPropertyId => VARIANT::from(true),
                UIA_IsKeyboardFocusablePropertyId => VARIANT::from(item.is_some()),
                UIA_HasKeyboardFocusPropertyId => VARIANT::from(s.focus == Some(self.id)),
                UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(true),
                UIA_IsOffscreenPropertyId => VARIANT::from(s.bounds.is_none()),
                UIA_ItemStatusPropertyId if item.is_some_and(|i| matches!(i.role, Role::Tab { selected: true })) => VARIANT::from(crate::i18n::tr("Selected")),
                _ => VARIANT::default(),
            })
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        if self.id != ROOT {
            return absent();
        }
        let hwnd = self.with(|s, _| Ok(to_hwnd(s.hwnd)))?;
        unsafe { UiaHostProviderFromHwnd(hwnd) }
    }
}

impl IRawElementProviderFragment_Impl for Provider_Impl {
    fn Navigate(&self, direction: NavigateDirection) -> Result<IRawElementProviderFragment> {
        self.with(|s, e| {
            let pos = e.and_then(|e| s.items.iter().position(|n| n.id == e.id));
            let id = match (pos, direction) {
                (None, NavigateDirection_FirstChild) => s.items.first().map(|n| n.id),
                (None, NavigateDirection_LastChild) => s.items.last().map(|n| n.id),
                (Some(_), NavigateDirection_Parent) => Some(ROOT),
                (Some(i), NavigateDirection_NextSibling) => s.items.get(i + 1).map(|n| n.id),
                (Some(i), NavigateDirection_PreviousSibling) => i.checked_sub(1).map(|i| s.items[i].id),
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
        self.with(|s, item| {
            Ok(item.map(|i| i.rect).or(s.bounds).map_or_else(UiaRect::default, |r| UiaRect {
                left: f64::from(r.left),
                top: f64::from(r.top),
                width: f64::from(r.width()),
                height: f64::from(r.height()),
            }))
        })
    }

    fn GetEmbeddedFragmentRoots(&self) -> Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> Result<()> {
        if self.id == ROOT {
            return Ok(());
        }
        self.queue(Input::Focus)
    }

    fn FragmentRoot(&self) -> Result<IRawElementProviderFragmentRoot> {
        self.with(|_, _| Ok(self.other(ROOT).into()))
    }
}

impl IRawElementProviderFragmentRoot_Impl for Provider_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> Result<IRawElementProviderFragment> {
        self.with(|s, _| {
            let (x, y) = (x.floor() as i32, y.floor() as i32);
            if s.bounds.is_none_or(|bounds| !bounds.contains(x, y)) {
                return absent();
            }
            let id = s.items.iter().rev().find(|item| item.rect.contains(x, y)).map_or(ROOT, |item| item.id);
            Ok(self.other(id).into())
        })
    }

    fn GetFocus(&self) -> Result<IRawElementProviderFragment> {
        self.with(|s, _| s.focus.map_or_else(absent, |id| Ok(self.other(id).into())))
    }
}

impl IInvokeProvider_Impl for Provider_Impl {
    fn Invoke(&self) -> Result<()> {
        self.queue(Input::Invoke)
    }
}

impl IRangeValueProvider_Impl for Provider_Impl {
    fn SetValue(&self, value: f64) -> Result<()> {
        self.queue(Input::SetValue(value))
    }
    fn Value(&self) -> Result<f64> {
        self.with(|_, i| match i.map(|i| i.role) {
            Some(Role::Range(value)) => Ok(value),
            _ => Err(E_NOTIMPL.into()),
        })
    }
    fn IsReadOnly(&self) -> Result<BOOL> {
        Ok(BOOL(0))
    }
    fn Maximum(&self) -> Result<f64> {
        Ok(100.0)
    }
    fn Minimum(&self) -> Result<f64> {
        Ok(0.0)
    }
    fn LargeChange(&self) -> Result<f64> {
        Ok(10.0)
    }
    fn SmallChange(&self) -> Result<f64> {
        Ok(5.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b06_notch_provider_exposes_named_range_and_rejects_old_target() {
        use crate::panels::PanelId;
        use windows::core::BSTR;
        let mut access = Access::new(HWND::default());
        let rect = RectI { left: -100, top: 10, right: -60, bottom: 30 };
        access.sync(
            Some(rect),
            vec![
                Control { action: Action::SelectTab(PanelId::Music), name: "Music".into(), rect, role: Role::Tab { selected: true } },
                Control { action: Action::VolumeBar, name: "Volume".into(), rect, role: Role::Range(32.0) },
            ],
            Some(&Action::VolumeBar),
        );
        let root: IRawElementProviderFragment = provider(&access.shared, ROOT).cast().unwrap();
        let first = unsafe { root.Navigate(NavigateDirection_FirstChild) }.unwrap();
        let slider: IRawElementProviderSimple = unsafe { first.Navigate(NavigateDirection_NextSibling) }.unwrap().cast().unwrap();
        let name = BSTR::try_from(&unsafe { slider.GetPropertyValue(UIA_NamePropertyId) }.unwrap()).unwrap();
        assert_eq!(String::from_utf16_lossy(&name), "Volume");
        assert!(bool::try_from(&unsafe { slider.GetPropertyValue(UIA_HasKeyboardFocusPropertyId) }.unwrap()).unwrap());
        let range: IRangeValueProvider = unsafe { slider.GetPatternProvider(UIA_RangeValuePatternId) }.unwrap().cast().unwrap();
        assert_eq!(unsafe { range.Value() }.unwrap(), 32.0);
        assert_eq!(unsafe { range.SetValue(101.0) }.unwrap_err().code(), E_INVALIDARG);
        access.invalidate();
        access.sync(None, Vec::new(), None);
        assert_eq!(unsafe { range.Value() }.unwrap_err().code(), gone().code());
    }
}
