//! Wi-Fi: radio, scan results, joining and leaving networks. NetworkManager
//! on the tablet (`networkmanager.rs`), a scripted fake in the simulator.

use std::io;

/// One network in range, merged across its access points (strongest wins).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    /// Signal, 0..=100.
    pub strength: u8,
    /// Needs a password (WPA/WPA2/WPA3 personal).
    pub secure: bool,
    /// NetworkManager has a saved connection for it.
    pub saved: bool,
    /// The network we are connected (or connecting) to.
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WifiState {
    /// Radio off.
    Off,
    Disconnected,
    Connecting(String),
    Connected(String),
    /// The last join failed (wrong password, out of range…). Shown until the
    /// next join or until the radio is switched.
    Failed { ssid: String, reason: String },
}

pub trait Wifi {
    /// Current state. Cheap enough to poll every couple of seconds.
    fn state(&mut self) -> io::Result<WifiState>;
    fn set_enabled(&mut self, on: bool) -> io::Result<()>;
    /// Ask for a fresh scan; results show up in [`Self::networks`] over the
    /// next few seconds.
    fn scan(&mut self) -> io::Result<()>;
    /// Networks in range, one per SSID: active first, then saved, then by
    /// signal.
    fn networks(&mut self) -> io::Result<Vec<WifiNetwork>>;
    /// Join `ssid`. `password: None` uses the saved connection (or none, for
    /// an open network); `Some` replaces any saved password.
    fn connect(&mut self, ssid: &str, password: Option<&str>) -> io::Result<()>;
    fn disconnect(&mut self) -> io::Result<()>;
    /// Delete the saved connection for `ssid`.
    fn forget(&mut self, ssid: &str) -> io::Result<()>;
    /// The tablet's IPv4 address on Wi-Fi, while it has one.
    fn address(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// Order networks for display and keep one entry per SSID.
pub fn tidy(mut nets: Vec<WifiNetwork>) -> Vec<WifiNetwork> {
    nets.retain(|n| !n.ssid.is_empty());
    nets.sort_by(|a, b| a.ssid.cmp(&b.ssid).then(b.strength.cmp(&a.strength)));
    let mut out: Vec<WifiNetwork> = Vec::with_capacity(nets.len());
    for n in nets {
        match out.last_mut() {
            Some(last) if last.ssid == n.ssid => {
                last.saved |= n.saved;
                last.active |= n.active;
                last.secure |= n.secure;
            }
            _ => out.push(n),
        }
    }
    out.sort_by(|a, b| {
        b.active.cmp(&a.active).then(b.saved.cmp(&a.saved)).then(b.strength.cmp(&a.strength)).then(a.ssid.cmp(&b.ssid))
    });
    out
}

/// Simulator stand-in. "password" is the password of every secure network;
/// a join takes two polls of [`Wifi::state`].
#[derive(Debug)]
pub struct FakeWifi {
    on: bool,
    nets: Vec<WifiNetwork>,
    pending: Option<(String, bool, u8)>,
    connected: Option<String>,
    failed: Option<String>,
}

impl Default for FakeWifi {
    fn default() -> Self {
        let net = |ssid: &str, strength, secure, saved| WifiNetwork { ssid: ssid.into(), strength, secure, saved, active: false };
        Self {
            on: true,
            nets: vec![
                net("Hotspot", 80, true, true),
                net("Office", 62, true, true),
                net("Cafe guest", 45, false, false),
                net("Neighbours 5G", 30, true, false),
            ],
            pending: None,
            connected: Some("Hotspot".into()),
            failed: None,
        }
    }
}

impl Wifi for FakeWifi {
    fn state(&mut self) -> io::Result<WifiState> {
        if !self.on {
            return Ok(WifiState::Off);
        }
        if let Some((ssid, ok, polls)) = self.pending.take() {
            if polls < 2 {
                self.pending = Some((ssid.clone(), ok, polls + 1));
                return Ok(WifiState::Connecting(ssid));
            }
            if ok {
                self.connected = Some(ssid);
            } else {
                self.connected = None;
                self.failed = Some(ssid);
            }
        }
        Ok(match (&self.connected, &self.failed) {
            (Some(s), _) => WifiState::Connected(s.clone()),
            (None, Some(s)) => WifiState::Failed { ssid: s.clone(), reason: "Wrong password".into() },
            (None, None) => WifiState::Disconnected,
        })
    }

    fn set_enabled(&mut self, on: bool) -> io::Result<()> {
        self.on = on;
        self.failed = None;
        Ok(())
    }

    fn scan(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn networks(&mut self) -> io::Result<Vec<WifiNetwork>> {
        if !self.on {
            return Ok(Vec::new());
        }
        let current = self.pending.as_ref().map(|p| &p.0).or(self.connected.as_ref());
        let nets = self.nets.iter().map(|n| WifiNetwork { active: Some(&n.ssid) == current, ..n.clone() }).collect();
        Ok(tidy(nets))
    }

    fn connect(&mut self, ssid: &str, password: Option<&str>) -> io::Result<()> {
        let Some(net) = self.nets.iter_mut().find(|n| n.ssid == ssid) else {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("{ssid:?} is not in range")));
        };
        let ok = !net.secure || password.map_or(net.saved, |p| p == "password");
        if ok && net.secure {
            net.saved = true;
        }
        self.failed = None;
        self.connected = None;
        self.pending = Some((ssid.to_owned(), ok, 0));
        Ok(())
    }

    fn disconnect(&mut self) -> io::Result<()> {
        self.connected = None;
        self.pending = None;
        Ok(())
    }

    fn address(&mut self) -> io::Result<Option<String>> {
        Ok(self.connected.is_some().then(|| "192.168.1.42".to_string()))
    }

    fn forget(&mut self, ssid: &str) -> io::Result<()> {
        if let Some(n) = self.nets.iter_mut().find(|n| n.ssid == ssid) {
            n.saved = false;
        }
        if self.connected.as_deref() == Some(ssid) {
            self.connected = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidy_merges_and_orders() {
        let n = |ssid: &str, strength, saved, active| WifiNetwork { ssid: ssid.into(), strength, secure: true, saved, active };
        let out = tidy(vec![n("b", 90, false, false), n("a", 20, true, false), n("c", 10, false, true), n("b", 40, true, false), n("", 99, false, false)]);
        let names: Vec<_> = out.iter().map(|n| (n.ssid.as_str(), n.strength, n.saved)).collect();
        assert_eq!(names, [("c", 10, false), ("b", 90, true), ("a", 20, true)]);
    }

    #[test]
    fn fake_join_with_password() {
        let mut w = FakeWifi::default();
        w.connect("Neighbours 5G", Some("nope")).unwrap();
        assert_eq!(w.state().unwrap(), WifiState::Connecting("Neighbours 5G".into()));
        w.state().unwrap();
        assert!(matches!(w.state().unwrap(), WifiState::Failed { .. }));
        w.connect("Neighbours 5G", Some("password")).unwrap();
        for _ in 0..3 {
            w.state().unwrap();
        }
        assert_eq!(w.state().unwrap(), WifiState::Connected("Neighbours 5G".into()));
        assert!(w.networks().unwrap()[0].active && w.networks().unwrap()[0].saved);
    }
}
