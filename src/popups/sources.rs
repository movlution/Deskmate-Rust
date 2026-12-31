//! Where popups come from. Each source only sends `AppEvent`s; the app
//! decides whether to show them (`popups.*` flags) and how.
//!
//! - Volume / mic: `IAudioEndpointVolumeCallback` on the default render and
//!   capture endpoints, re-bound when the default device changes.
//! - Caps lock: raw keyboard input (`RIDEV_INPUTSINK`) delivered as `WM_INPUT`.
//! - Brightness: `GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS` power notifications.
//! - Bluetooth: `DeviceWatcher`s on connected Classic and LE devices.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI8, Ordering};

use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice};
use windows::Devices::Enumeration::{DeviceInformation, DeviceWatcher};
use windows::Foundation::{IReference, TypedEventHandler};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl};
use windows::Win32::Media::Audio::{
    AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, eCapture, eConsole,
    eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Power::{HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::SystemServices::GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS;
use windows::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE, RegisterRawInputDevices};
use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_WINDOW_HANDLE, PBT_POWERSETTINGCHANGE};
use windows::core::{HSTRING, IInspectable, Interface, PCWSTR, Result, implement};

use crate::events::{AppEvent, EventSender};
use crate::log;

// ---------------------------------------------------------------- audio

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCallback {
    tx: EventSender,
    capture: bool,
    /// Last mute state seen (-1 = unknown) so the mic reports changes only.
    last_muted: AtomicI8,
}

impl IAudioEndpointVolumeCallback_Impl for VolumeCallback_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        // SAFETY: the audio service passes a valid pointer for the call.
        let Some(d) = (unsafe { data.as_ref() }) else { return Ok(()) };
        let muted = d.bMuted.as_bool();
        if self.capture {
            let prev = self.last_muted.swap(muted as i8, Ordering::Relaxed);
            if prev != muted as i8 {
                self.tx.send(AppEvent::MicMuted(muted));
            }
        } else {
            self.tx.send(AppEvent::Volume { level: d.fMasterVolume, muted });
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceCallback {
    tx: EventSender,
}

impl IMMNotificationClient_Impl for DeviceCallback_Impl {
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, _flow: EDataFlow, role: ERole, _id: &PCWSTR) -> Result<()> {
        // Fires once per role; one is enough. Re-binding happens on the UI
        // thread (registering from inside this callback is not allowed).
        if role == eConsole {
            self.tx.send(AppEvent::AudioDeviceChanged);
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

struct Bound {
    endpoint: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
}

impl Drop for Bound {
    fn drop(&mut self) {
        unsafe {
            let _ = self.endpoint.UnregisterControlChangeNotify(&self.callback);
        }
    }
}

/// Volume and mic-mute watcher for the default devices.
pub struct AudioWatch {
    tx: EventSender,
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    render: Option<Bound>,
    capture: Option<Bound>,
}

impl AudioWatch {
    pub fn new(tx: EventSender) -> Result<Self> {
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let client: IMMNotificationClient = DeviceCallback { tx: tx.clone() }.into();
            enumerator.RegisterEndpointNotificationCallback(&client)?;
            let mut w = AudioWatch { tx, enumerator, client, render: None, capture: None };
            w.rebind();
            Ok(w)
        }
    }

    /// (Re)binds to the current default render and capture endpoints.
    pub fn rebind(&mut self) {
        self.render = self.bind(eRender, false);
        self.capture = self.bind(eCapture, true);
    }

    fn bind(&self, flow: EDataFlow, capture: bool) -> Option<Bound> {
        unsafe {
            let device = self.enumerator.GetDefaultAudioEndpoint(flow, eConsole).ok()?;
            let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
            let muted = endpoint.GetMute().map(|m| m.as_bool() as i8).unwrap_or(-1);
            let callback: IAudioEndpointVolumeCallback = VolumeCallback { tx: self.tx.clone(), capture, last_muted: AtomicI8::new(muted) }.into();
            if let Err(e) = endpoint.RegisterControlChangeNotify(&callback) {
                log::debug(&format!("volume notify failed: {e}"));
                return None;
            }
            Some(Bound { endpoint, callback })
        }
    }
}

impl Drop for AudioWatch {
    fn drop(&mut self) {
        self.render = None;
        self.capture = None;
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

// ------------------------------------------------------------ caps lock

/// Asks for keyboard raw input even while another app has focus.
pub fn register_caps_lock(hwnd: HWND) -> Result<()> {
    let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd };
    unsafe { RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32) }
}

/// Stops raw keyboard input (caps lock popups turned off).
pub fn unregister_caps_lock() {
    let dev = RAWINPUTDEVICE { usUsagePage: 0x01, usUsage: 0x06, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
    unsafe {
        let _ = RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32);
    }
}

pub use crate::platform::keyhook::RawKeyboardEvent;

/// From `WM_INPUT`: reads a keyboard raw input event once via Layer 1 `platform::keyhook`.
pub fn raw_keyboard_input(lparam: LPARAM) -> Option<RawKeyboardEvent> {
    crate::platform::keyhook::read_raw_keyboard(lparam)
}

/// From `WM_INPUT`: on a Caps Lock key release, the new caps lock state.
#[allow(dead_code)]
pub fn caps_lock_from_raw_input(lparam: LPARAM) -> Option<bool> {
    raw_keyboard_input(lparam).and_then(|e| e.caps_lock_on)
}

// ----------------------------------------------------------- brightness

/// Registers for brightness changes; Windows sends the current value once
/// right away, which the caller should ignore.
pub fn register_brightness(hwnd: HWND) -> Option<HPOWERNOTIFY> {
    unsafe { RegisterPowerSettingNotification(HANDLE(hwnd.0), &GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS, DEVICE_NOTIFY_WINDOW_HANDLE).ok() }
}

pub fn unregister_brightness(h: HPOWERNOTIFY) {
    unsafe {
        let _ = UnregisterPowerSettingNotification(h);
    }
}

/// From `WM_POWERBROADCAST`: the new brightness percentage, if that's what it is.
pub fn brightness_from_broadcast(wparam: WPARAM, lparam: LPARAM) -> Option<u8> {
    if wparam.0 as u32 != PBT_POWERSETTINGCHANGE {
        return None;
    }
    // SAFETY: for PBT_POWERSETTINGCHANGE, lparam points at a POWERBROADCAST_SETTING.
    let s = unsafe { (lparam.0 as *const POWERBROADCAST_SETTING).as_ref()? };
    if s.PowerSetting != GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS || s.DataLength < 4 {
        return None;
    }
    let v = unsafe { std::ptr::read_unaligned(s.Data.as_ptr() as *const u32) };
    Some(v.min(100) as u8)
}

// ------------------------------------------------------------ bluetooth

/// `DEVPKEY_Bluetooth_Battery`, when the device exposes it.
const BATTERY_KEY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";

/// Watches for Bluetooth devices connecting (Classic and LE).
pub struct BluetoothWatch {
    watchers: Vec<DeviceWatcher>,
}

impl BluetoothWatch {
    pub fn new(tx: EventSender) -> Result<Self> {
        let selectors = [
            BluetoothDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected)?,
            BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected)?,
        ];
        let mut watchers = Vec::new();
        for sel in selectors {
            let props: windows::Foundation::Collections::IIterable<HSTRING> = vec![HSTRING::from(BATTERY_KEY)].into();
            let w = DeviceInformation::CreateWatcherAqsFilterAndAdditionalProperties(&sel, &props)?;
            // Devices already connected at startup arrive before
            // EnumerationCompleted; only later arrivals are "just connected".
            let ready = Arc::new(AtomicBool::new(false));
            let r = ready.clone();
            w.EnumerationCompleted(&TypedEventHandler::new(move |_, _| {
                r.store(true, Ordering::Relaxed);
                Ok(())
            }))?;
            let tx = tx.clone();
            w.Added(&TypedEventHandler::new(move |_, info: windows::core::Ref<DeviceInformation>| {
                if !ready.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if let Some(info) = info.as_ref() {
                    let name = info.Name().map(|n| n.to_string_lossy()).unwrap_or_default();
                    let battery = read_battery(info);
                    if !name.is_empty() {
                        tx.send(AppEvent::BluetoothConnected { name, battery });
                    }
                }
                Ok(())
            }))?;
            w.Start()?;
            watchers.push(w);
        }
        Ok(BluetoothWatch { watchers })
    }
}

fn read_battery(info: &DeviceInformation) -> Option<u8> {
    let v: IInspectable = info.Properties().ok()?.Lookup(&HSTRING::from(BATTERY_KEY)).ok()?;
    let r: IReference<u8> = v.cast().ok()?;
    r.Value().ok()
}

impl Drop for BluetoothWatch {
    fn drop(&mut self) {
        for w in &self.watchers {
            let _ = w.Stop();
        }
    }
}
