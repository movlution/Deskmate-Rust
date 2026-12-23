//! Read-only battery telemetry for connected Bluetooth devices. Windows' device
//! property can be slow or absent; never hold up discovery, user commands, or UI.
//! Based on PixelPerch #36 (2887a61/f5930dd). No network, no disk and no device writes.
use super::{BtDevice, address_in_path};
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Devices::Enumeration::{DeviceInformation,DeviceInformationKind};
use windows::Foundation::Collections::IIterable;
use windows::Win32::System::Com::{CoInitializeEx,CoUninitialize,COINIT_MULTITHREADED};
use windows::core::{HSTRING,Interface};

const PROPERTY: &str = "{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2";
const TTL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Cache {
    running: bool,
    epoch: u64,
    wanted: Vec<String>,
    last: Option<Instant>,
    known: BTreeMap<String,u8>,
}
impl Cache {
    fn observe(&mut self, wanted: &[String]) {
        if self.wanted.as_slice() != wanted {
            self.epoch = self.epoch.wrapping_add(1);
            self.wanted = wanted.to_vec();
            self.last = None;
            self.known.clear();
        }
    }
    fn publish(&mut self, epoch: u64, now: Instant, values: BTreeMap<String,u8>) {
        self.running = false;
        if epoch == self.epoch {
            self.last = Some(now);
            self.known = values;
        }
    }
}
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

/// Return only the last confirmed percentage for precisely this connected device;
/// two competing Dock/Notch refreshes share at most one background query.
pub(super) fn annotate(devices: &mut [BtDevice]) {
    let mut wanted: Vec<String> = devices.iter().filter(|d| d.connected).map(|d| d.address.clone()).collect();
    wanted.sort();
    wanted.dedup();
    let lock = CACHE.get_or_init(Default::default);
    let mut cache = lock.lock().unwrap_or_else(|e| e.into_inner());
    cache.observe(&wanted);
    let fresh = cache.last.is_some_and(|at| at.elapsed() < TTL);
    for d in devices {
        d.battery = if fresh && d.connected { cache.known.get(&d.address).copied() } else { None };
    }
    if fresh || cache.running || wanted.is_empty() { return; }
    cache.running = true;
    let epoch = cache.epoch;
    drop(cache);
    if std::thread::Builder::new().name("bluetooth-battery".into()).spawn(move || {
        // A panic or a stuck provider must not spawn more native probes.
        let values = std::panic::catch_unwind(|| read(&wanted)).unwrap_or_default();
        let mut cache = lock.lock().unwrap_or_else(|e| e.into_inner());
        cache.publish(epoch,Instant::now(),values);
    }).is_err() {
        lock.lock().unwrap_or_else(|e| e.into_inner()).running = false;
    }
}

fn read(wanted: &[String]) -> BTreeMap<String,u8> {
    let mut out = BTreeMap::new();
    if unsafe { CoInitializeEx(None,COINIT_MULTITHREADED) }.is_err() { return out; }
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize() } } }
    let _apartment = Apartment;
    let props=IIterable::<HSTRING>::from(vec![HSTRING::from(PROPERTY)]);
    let Ok(rows)=DeviceInformation::FindAllAsyncWithKindAqsFilterAndAdditionalProperties(
        &HSTRING::from("System.Devices.DeviceInstanceId:~<\"BTH\""), &props, DeviceInformationKind::Device
    ).and_then(|op| op.join()) else { return out };
    for row in rows {
        let Ok(path)=row.Id() else { continue };
        let path=path.to_string_lossy();
        let Some(addr)=wanted.iter().find(|addr|address_in_path(addr,&path)) else { continue };
        let Some(n)=row.Properties().ok().and_then(|p|p.Lookup(&HSTRING::from(PROPERTY)).ok())
            .and_then(|x|x.cast::<windows::Foundation::IPropertyValue>().ok()).and_then(|x|x.GetUInt8().ok()) else { continue };
        if n<=100 { out.insert(addr.clone(),n); }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_then_rejoin_rejects_an_old_result_even_for_the_same_device() {
        let mut c = Cache::default();
        let a = ["00:11:22:33:44:55".to_owned()];
        c.observe(&a);
        let first = c.epoch;
        let value = BTreeMap::from([(a[0].clone(), 80)]);
        c.publish(first,Instant::now(),value.clone());
        assert_eq!(c.known.get(&a[0]),Some(&80));
        c.running = true;
        c.observe(&[]);
        assert!(c.running && c.known.is_empty() && c.last.is_none());
        c.observe(&a);
        assert!(c.running && c.known.is_empty());
        c.publish(first,Instant::now(),value);
        assert!(!c.running && c.last.is_none() && c.known.is_empty());
        let current = c.epoch;
        c.publish(current,Instant::now(),BTreeMap::new());
        assert!(c.last.is_some() && c.known.get(&a[0]).is_none());
    }
}
