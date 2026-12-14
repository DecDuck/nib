//! Wi-Fi through NetworkManager's D-Bus API (`docs/system-apis.md`). Saved
//! connections are NetworkManager's own, so the networks xochitl knows keep
//! working, and ones joined here work in xochitl too.
//!
//! Every property is read with a plain `Properties.Get` / `GetAll` call (no
//! proxy cache), so a poll always sees current state.

use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};

use zbus::blocking::Connection;
use zbus::message::Message;
use zbus::zvariant::{DynamicType, ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::wifi::{tidy, Wifi, WifiNetwork, WifiState};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const SETTINGS_PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const CONNECTION: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
const IP4: &str = "org.freedesktop.NetworkManager.IP4Config";
const PROPS: &str = "org.freedesktop.DBus.Properties";

const DEVICE_TYPE_WIFI: u32 = 2;
// NMDeviceState.
const ACTIVATED: u32 = 100;
const ACTIVATING: std::ops::RangeInclusive<u32> = 40..=90;
// NM_802_11_AP_SEC_KEY_MGMT_PSK / _SAE.
const KEY_MGMT_PSK: u32 = 0x100;
const KEY_MGMT_SAE: u32 = 0x400;
/// Give up on a join NetworkManager never started.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

fn to_io(e: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::other(e)
}

struct AccessPoint {
    path: OwnedObjectPath,
    ssid: String,
    strength: u8,
    secure: bool,
    /// WPA3 only: join with SAE rather than a pre-shared key.
    sae_only: bool,
}

struct Pending {
    ssid: String,
    /// The connection this join created, deleted again if it fails.
    added: Option<OwnedObjectPath>,
    since: Instant,
    /// NetworkManager has started activating it.
    seen: bool,
}

pub struct NmWifi {
    conn: Connection,
    device: OwnedObjectPath,
    pending: Option<Pending>,
    failed: Option<(String, String)>,
}

impl NmWifi {
    /// Connect to the system bus and find the Wi-Fi device.
    pub fn connect() -> io::Result<Self> {
        let conn = Connection::system().map_err(to_io)?;
        let mut me = Self { conn, device: OwnedObjectPath::default(), pending: None, failed: None };
        me.device = me.find_device()?;
        Ok(me)
    }

    fn find_device(&self) -> io::Result<OwnedObjectPath> {
        let devices: Vec<OwnedObjectPath> = self.call(NM_PATH, NM, "GetDevices", &())?.body().deserialize().map_err(to_io)?;
        for d in devices {
            if self.get::<u32>(d.as_str(), DEVICE, "DeviceType")? == DEVICE_TYPE_WIFI {
                return Ok(d);
            }
        }
        Err(io::Error::new(io::ErrorKind::NotFound, "NetworkManager has no Wi-Fi device"))
    }

    /// The device's state. NetworkManager can replace the device object (seen
    /// across a suspend, `Devices/10` gone): then find it again rather than
    /// failing every poll from then on.
    fn current_state(&mut self) -> io::Result<u32> {
        match self.device_state() {
            Ok(state) => Ok(state),
            Err(e) => {
                let device = self.find_device().map_err(|_| e)?;
                eprintln!("nib-system: Wi-Fi device is now {}", device.as_str());
                self.device = device;
                self.device_state()
            }
        }
    }

    fn call<B: serde::Serialize + DynamicType>(&self, path: &str, iface: &str, method: &str, body: &B) -> io::Result<Message> {
        self.conn.call_method(Some(NM), path, Some(iface), method, body).map_err(to_io)
    }

    fn get_value(&self, path: &str, iface: &str, prop: &str) -> io::Result<OwnedValue> {
        self.call(path, PROPS, "Get", &(iface, prop))?.body().deserialize().map_err(to_io)
    }

    fn get<T: TryFrom<OwnedValue>>(&self, path: &str, iface: &str, prop: &str) -> io::Result<T>
    where
        T::Error: std::error::Error + Send + Sync + 'static,
    {
        T::try_from(self.get_value(path, iface, prop)?).map_err(to_io)
    }

    fn all(&self, path: &str, iface: &str) -> io::Result<HashMap<String, OwnedValue>> {
        self.call(path, PROPS, "GetAll", &(iface,))?.body().deserialize().map_err(to_io)
    }

    fn device_state(&self) -> io::Result<u32> {
        self.get(self.device.as_str(), DEVICE, "State")
    }

    /// Why the device last changed state (NMDeviceStateReason), as words.
    fn failure_reason(&self) -> String {
        let reason = self.get_value(self.device.as_str(), DEVICE, "StateReason").ok().and_then(|v| match &*v {
            Value::Structure(s) => s.fields().get(1).and_then(|f| u32::try_from(f).ok()),
            _ => None,
        });
        match reason {
            Some(7..=9) => "Wrong password".into(),
            Some(53) => "Network not found".into(),
            Some(11) => "Timed out".into(),
            _ => "Couldn't connect".into(),
        }
    }

    fn ssid_of(&self, ap: &str) -> Option<String> {
        if ap == "/" {
            return None;
        }
        let bytes: Vec<u8> = self.get(ap, AP, "Ssid").ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn active_ssid(&self) -> Option<String> {
        let ap: OwnedObjectPath = self.get(self.device.as_str(), WIRELESS, "ActiveAccessPoint").ok()?;
        self.ssid_of(ap.as_str())
    }

    fn access_points(&self) -> io::Result<Vec<AccessPoint>> {
        let paths: Vec<OwnedObjectPath> = self.call(self.device.as_str(), WIRELESS, "GetAllAccessPoints", &())?.body().deserialize().map_err(to_io)?;
        let mut out = Vec::with_capacity(paths.len());
        for p in paths {
            let Ok(props) = self.all(p.as_str(), AP) else { continue };
            let take = |k: &str| props.get(k).and_then(|v| v.try_clone().ok());
            let ssid: Vec<u8> = take("Ssid").and_then(|v| v.try_into().ok()).unwrap_or_default();
            let strength: u8 = take("Strength").and_then(|v| v.try_into().ok()).unwrap_or(0);
            let flags = |k: &str| -> u32 { take(k).and_then(|v| v.try_into().ok()).unwrap_or(0) };
            let (privacy, wpa, rsn) = (flags("Flags") & 1, flags("WpaFlags"), flags("RsnFlags"));
            let secure = privacy != 0 || wpa != 0 || rsn != 0;
            let sae_only = rsn & KEY_MGMT_SAE != 0 && (rsn | wpa) & KEY_MGMT_PSK == 0;
            out.push(AccessPoint { path: p, ssid: String::from_utf8_lossy(&ssid).into_owned(), strength, secure, sae_only });
        }
        Ok(out)
    }

    /// Saved Wi-Fi connections: (path, ssid).
    fn saved(&self) -> io::Result<Vec<(OwnedObjectPath, String)>> {
        let paths: Vec<OwnedObjectPath> = self.call(SETTINGS_PATH, SETTINGS, "ListConnections", &())?.body().deserialize().map_err(to_io)?;
        let mut out = Vec::new();
        for p in paths {
            let Ok(msg) = self.call(p.as_str(), CONNECTION, "GetSettings", &()) else { continue };
            let body = msg.body();
            let Ok(settings) = body.deserialize::<HashMap<String, HashMap<String, Value>>>() else { continue };
            let ssid = settings.get("802-11-wireless").and_then(|w| w.get("ssid")).and_then(|v| match v {
                Value::Array(a) => Some(a.iter().filter_map(|b| u8::try_from(b).ok()).collect::<Vec<u8>>()),
                _ => None,
            });
            if let Some(ssid) = ssid {
                out.push((p, String::from_utf8_lossy(&ssid).into_owned()));
            }
        }
        Ok(out)
    }

    fn delete(&self, connection: &str) {
        if let Err(e) = self.call(connection, CONNECTION, "Delete", &()) {
            eprintln!("nib-system: deleting connection {connection} failed: {e}");
        }
    }
}

impl Wifi for NmWifi {
    fn state(&mut self) -> io::Result<WifiState> {
        if !self.get::<bool>(NM_PATH, NM, "WirelessEnabled")? {
            return Ok(WifiState::Off);
        }
        let state = self.current_state()?;
        let active = if state == ACTIVATED { self.active_ssid() } else { None };
        if let Some(p) = &mut self.pending {
            if state == ACTIVATED && active.as_deref() == Some(p.ssid.as_str()) {
                self.pending = None;
            } else if ACTIVATING.contains(&state) {
                p.seen = true;
                return Ok(WifiState::Connecting(p.ssid.clone()));
            } else if p.seen || p.since.elapsed() > JOIN_TIMEOUT {
                let p = self.pending.take().expect("pending");
                if let Some(added) = &p.added {
                    // A failed new network leaves no saved connection behind.
                    self.delete(added.as_str());
                }
                self.failed = Some((p.ssid, self.failure_reason()));
            } else {
                // Still leaving the previous network.
                return Ok(WifiState::Connecting(p.ssid.clone()));
            }
        }
        if state == ACTIVATED {
            self.failed = None;
            return Ok(WifiState::Connected(active.unwrap_or_default()));
        }
        if ACTIVATING.contains(&state) {
            return Ok(WifiState::Connecting(self.active_ssid().unwrap_or_default()));
        }
        Ok(match &self.failed {
            Some((ssid, reason)) => WifiState::Failed { ssid: ssid.clone(), reason: reason.clone() },
            None => WifiState::Disconnected,
        })
    }

    /// The first address of the device's IPv4 configuration (`/` while it has none).
    fn address(&mut self) -> io::Result<Option<String>> {
        let config: OwnedObjectPath = self.get(self.device.as_str(), DEVICE, "Ip4Config")?;
        if config.as_str() == "/" {
            return Ok(None);
        }
        let data: Vec<HashMap<String, OwnedValue>> = self.get(config.as_str(), IP4, "AddressData")?;
        Ok(data.into_iter().find_map(|a| a.get("address").and_then(|v| v.try_clone().ok()).and_then(|v| String::try_from(v).ok())))
    }

    fn set_enabled(&mut self, on: bool) -> io::Result<()> {
        self.failed = None;
        self.pending = None;
        self.call(NM_PATH, PROPS, "Set", &(NM, "WirelessEnabled", Value::from(on)))?;
        Ok(())
    }

    fn scan(&mut self) -> io::Result<()> {
        // NetworkManager refuses scans too soon after the last one; that is
        // fine, its results are recent.
        let options: HashMap<&str, Value> = HashMap::new();
        if let Err(e) = self.call(self.device.as_str(), WIRELESS, "RequestScan", &(options,)) {
            eprintln!("nib-system: Wi-Fi scan not started: {e}");
        }
        Ok(())
    }

    fn networks(&mut self) -> io::Result<Vec<WifiNetwork>> {
        if !self.get::<bool>(NM_PATH, NM, "WirelessEnabled")? {
            return Ok(Vec::new());
        }
        let saved: Vec<String> = self.saved()?.into_iter().map(|(_, s)| s).collect();
        let active = self.pending.as_ref().map(|p| p.ssid.clone()).or_else(|| self.active_ssid());
        let nets = self
            .access_points()?
            .into_iter()
            .map(|ap| WifiNetwork {
                saved: saved.contains(&ap.ssid),
                active: active.as_deref() == Some(ap.ssid.as_str()),
                ssid: ap.ssid,
                strength: ap.strength,
                secure: ap.secure,
            })
            .collect();
        Ok(tidy(nets))
    }

    fn connect(&mut self, ssid: &str, password: Option<&str>) -> io::Result<()> {
        let aps = self.access_points()?;
        let ap = aps
            .iter()
            .filter(|a| a.ssid == ssid)
            .max_by_key(|a| a.strength)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{ssid:?} is not in range")))?;
        let saved: Vec<OwnedObjectPath> = self.saved()?.into_iter().filter(|(_, s)| s == ssid).map(|(p, _)| p).collect();
        let device = ObjectPath::try_from(self.device.as_str()).map_err(to_io)?;
        self.failed = None;

        if let (None, Some(conn)) = (password, saved.first()) {
            let root = ObjectPath::try_from("/").map_err(to_io)?;
            self.call(NM_PATH, NM, "ActivateConnection", &(conn, &device, &root))?;
            self.pending = Some(Pending { ssid: ssid.to_owned(), added: None, since: Instant::now(), seen: false });
            return Ok(());
        }
        // A new password replaces the saved one.
        for conn in &saved {
            self.delete(conn.as_str());
        }
        let mut settings: HashMap<&str, HashMap<&str, Value>> = HashMap::new();
        if let (true, Some(psk)) = (ap.secure, password) {
            let key_mgmt = if ap.sae_only { "sae" } else { "wpa-psk" };
            settings.insert("802-11-wireless-security", HashMap::from([("key-mgmt", Value::from(key_mgmt)), ("psk", Value::from(psk))]));
        }
        let ap_path = ObjectPath::try_from(ap.path.as_str()).map_err(to_io)?;
        let reply = self.call(NM_PATH, NM, "AddAndActivateConnection", &(settings, &device, &ap_path))?;
        let (added, _active): (OwnedObjectPath, OwnedObjectPath) = reply.body().deserialize().map_err(to_io)?;
        self.pending = Some(Pending { ssid: ssid.to_owned(), added: Some(added), since: Instant::now(), seen: false });
        Ok(())
    }

    fn disconnect(&mut self) -> io::Result<()> {
        self.pending = None;
        self.call(self.device.as_str(), DEVICE, "Disconnect", &())?;
        Ok(())
    }

    fn forget(&mut self, ssid: &str) -> io::Result<()> {
        for (path, s) in self.saved()? {
            if s == ssid {
                self.delete(path.as_str());
            }
        }
        Ok(())
    }
}
