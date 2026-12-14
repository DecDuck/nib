//! Wi-Fi in the UI: polls the Wi-Fi service into the `Net` global and handles
//! its callbacks (radio, scan, join, disconnect, forget, password keys).
//!
//! Properties are written only when they change, so an idle poll costs no
//! panel refresh. The network list is only refreshed while Settings > Wi-Fi
//! is showing.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle as _, Global as _, ModelRc, VecModel};

use nib_system::{WifiNetwork, WifiState};

use crate::app::{AppWindow, Net, Page, WifiNet};
use crate::services::Shared;

/// How often the connection state is read.
const POLL: Duration = Duration::from_secs(2);
/// How often the list is re-read while Settings > Wi-Fi is open.
const LIST_EVERY: Duration = Duration::from_secs(10);
/// After a scan request, re-read the list on every poll for this long.
const SCAN_WINDOW: Duration = Duration::from_secs(8);
/// Rows shown; the pane does not scroll.
const MAX_NETWORKS: usize = 12;

#[derive(Default)]
struct Poll {
    /// Last list pushed to the UI.
    shown: Vec<WifiNetwork>,
    listed_at: Option<Instant>,
    scan_until: Option<Instant>,
    pane_open: bool,
}

/// True while Settings > Wi-Fi is on screen.
fn pane_visible(ui: &AppWindow) -> bool {
    ui.get_page() == Page::Settings && ui.get_settings_section() == 0
}

fn update_state(ui: &AppWindow, services: &Shared) {
    let state = services.borrow_mut().wifi.state();
    let net = Net::get(ui);
    let (on, name, ssid, reason) = match state {
        Ok(WifiState::Off) => (false, "off", String::new(), String::new()),
        Ok(WifiState::Disconnected) => (true, "disconnected", String::new(), String::new()),
        Ok(WifiState::Connecting(s)) => (true, "connecting", s, String::new()),
        Ok(WifiState::Connected(s)) => (true, "connected", s, String::new()),
        Ok(WifiState::Failed { ssid, reason }) => (true, "failed", ssid, reason),
        Err(e) => {
            eprintln!("nib-tablet: Wi-Fi state unavailable: {e}");
            return;
        }
    };
    if net.get_on() != on {
        net.set_on(on);
    }
    if net.get_state() != name {
        net.set_state(name.into());
    }
    if net.get_ssid() != ssid.as_str() {
        net.set_ssid(ssid.into());
    }
    if net.get_reason() != reason.as_str() {
        net.set_reason(reason.into());
    }
    let address = match name {
        "connected" => services.borrow_mut().wifi.address().unwrap_or_else(|e| {
            eprintln!("nib-tablet: Wi-Fi address unavailable: {e}");
            None
        }),
        _ => None,
    }
    .unwrap_or_default();
    if net.get_address() != address.as_str() {
        net.set_address(address.into());
    }
}

fn update_list(ui: &AppWindow, services: &Shared, poll: &mut Poll) {
    poll.listed_at = Some(Instant::now());
    let mut nets = match services.borrow_mut().wifi.networks() {
        Ok(n) => n,
        Err(e) => {
            eprintln!("nib-tablet: Wi-Fi networks unavailable: {e}");
            return;
        }
    };
    nets.truncate(MAX_NETWORKS);
    if nets == poll.shown {
        return;
    }
    let rows: Vec<WifiNet> = nets
        .iter()
        .map(|n| WifiNet { ssid: n.ssid.as_str().into(), strength: n.strength.into(), secure: n.secure, saved: n.saved, active: n.active })
        .collect();
    Net::get(ui).set_networks(ModelRc::new(VecModel::from(rows)));
    poll.shown = nets;
}

fn scan(services: &Shared, poll: &mut Poll) {
    if let Err(e) = services.borrow_mut().wifi.scan() {
        eprintln!("nib-tablet: Wi-Fi scan failed: {e}");
    }
    poll.scan_until = Some(Instant::now() + SCAN_WINDOW);
}

/// Hook up `Net` and start polling. Keep the returned timer alive.
pub fn attach(ui: &AppWindow, services: &Shared) -> slint::Timer {
    let poll = Rc::new(RefCell::new(Poll::default()));
    update_state(ui, services);
    update_list(ui, services, &mut poll.borrow_mut());
    let net = Net::get(ui);

    let (weak, svc, p) = (ui.as_weak(), services.clone(), poll.clone());
    net.on_set_enabled(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        if let Err(e) = svc.borrow_mut().wifi.set_enabled(on) {
            eprintln!("nib-tablet: Wi-Fi radio switch failed: {e}");
        }
        update_state(&ui, &svc);
        let mut p = p.borrow_mut();
        if on {
            scan(&svc, &mut p);
        }
        update_list(&ui, &svc, &mut p);
    });

    let (weak, svc, p) = (ui.as_weak(), services.clone(), poll.clone());
    net.on_scan(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut p = p.borrow_mut();
        scan(&svc, &mut p);
        update_list(&ui, &svc, &mut p);
    });

    let (weak, svc, p) = (ui.as_weak(), services.clone(), poll.clone());
    net.on_join(move |ssid, password| {
        let Some(ui) = weak.upgrade() else { return };
        let password = (!password.is_empty()).then_some(password.as_str());
        if let Err(e) = svc.borrow_mut().wifi.connect(&ssid, password) {
            eprintln!("nib-tablet: joining {ssid:?} failed: {e}");
            let net = Net::get(&ui);
            net.set_state("failed".into());
            net.set_ssid(ssid.clone());
            net.set_reason(e.to_string().into());
            return;
        }
        Net::get(&ui).set_password("".into());
        update_state(&ui, &svc);
        update_list(&ui, &svc, &mut p.borrow_mut());
    });

    let (weak, svc, p) = (ui.as_weak(), services.clone(), poll.clone());
    net.on_disconnect(move || {
        let Some(ui) = weak.upgrade() else { return };
        if let Err(e) = svc.borrow_mut().wifi.disconnect() {
            eprintln!("nib-tablet: Wi-Fi disconnect failed: {e}");
        }
        update_state(&ui, &svc);
        update_list(&ui, &svc, &mut p.borrow_mut());
    });

    let (weak, svc, p) = (ui.as_weak(), services.clone(), poll.clone());
    net.on_forget(move |ssid| {
        let Some(ui) = weak.upgrade() else { return };
        if let Err(e) = svc.borrow_mut().wifi.forget(&ssid) {
            eprintln!("nib-tablet: forgetting {ssid:?} failed: {e}");
        }
        update_state(&ui, &svc);
        update_list(&ui, &svc, &mut p.borrow_mut());
    });

    let weak = ui.as_weak();
    net.on_key(move |key| {
        let Some(ui) = weak.upgrade() else { return };
        let net = Net::get(&ui);
        let mut text = net.get_password().to_string();
        if key == "back" {
            text.pop();
        } else {
            text.push_str(&key);
        }
        net.set_password(text.into());
    });

    let timer = slint::Timer::default();
    let (weak, svc) = (ui.as_weak(), services.clone());
    timer.start(slint::TimerMode::Repeated, POLL, move || {
        let Some(ui) = weak.upgrade() else { return };
        update_state(&ui, &svc);
        let mut p = poll.borrow_mut();
        let visible = pane_visible(&ui);
        let opened = visible && !p.pane_open;
        p.pane_open = visible;
        if opened {
            scan(&svc, &mut p);
        }
        let now = Instant::now();
        let scanning = p.scan_until.is_some_and(|t| now < t);
        let stale = p.listed_at.is_none_or(|t| now - t >= LIST_EVERY);
        if visible && (opened || scanning || stale) {
            update_list(&ui, &svc, &mut p);
        }
    });
    timer
}
