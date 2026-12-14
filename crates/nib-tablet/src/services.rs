//! System services (frontlight, battery, power, Wi-Fi) and their status-bar
//! wiring. Wi-Fi's own UI glue is in `wifi_ui.rs`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle as _, Global as _};

use nib_system::{Battery, ChargeState, FakeBattery, FakeFrontlight, FakePasscode, FakePower, FakeWifi, Frontlight, Power, Wifi};

use crate::app::{AppWindow, PowerUi};
use crate::library_ui::LibraryUi;
use crate::sleep;

/// How often the status bar re-reads the full battery status.
const BATTERY_POLL: Duration = Duration::from_secs(30);
/// How often the charger cable is checked, so plug/unplug shows promptly.
const CABLE_POLL: Duration = Duration::from_secs(2);
/// Frontlight change per tap of the − / + buttons.
const LIGHT_STEP: i32 = 10;
/// Minutes without input before sleeping (0 = never), in the library's
/// `.settings`; [`SLEEP_MINUTES`] until changed.
const SLEEP_SETTING: &str = "power.sleep-minutes";
const SLEEP_MINUTES: i32 = 15;

pub struct Services {
    pub frontlight: Box<dyn Frontlight>,
    pub battery: Box<dyn Battery>,
    pub power: Box<dyn Power>,
    pub wifi: Box<dyn Wifi>,
    /// The device passcode (Settings > Passcode; the boot asks for it in
    /// `unlock.rs`). Shared with the thread that changes it.
    pub passcode: crate::passcode_ui::SharedPasscode,
}

pub type Shared = Rc<RefCell<Services>>;

impl Services {
    /// Simulator / test stand-ins.
    pub fn fake() -> Self {
        Self {
            frontlight: Box::new(FakeFrontlight { percent: 40 }),
            battery: Box::new(FakeBattery::default()),
            power: Box::new(FakePower::default()),
            wifi: Box::new(FakeWifi::default()),
            passcode: std::sync::Arc::new(std::sync::Mutex::new(Box::new(FakePasscode::new("1234")))),
        }
    }

    /// The real tablet. Any service that fails to open falls back to a fake.
    #[cfg(feature = "device")]
    pub fn device() -> Self {
        use nib_system::{LogindPower, NmWifi, SysfsBattery, SysfsFrontlight};
        let warn = |what: &str, e: &std::io::Error| eprintln!("nib-tablet: {what} unavailable ({e}), using a fake");
        let fake = Self::fake();
        Self {
            frontlight: SysfsFrontlight::open().map_or_else(|e| { warn("frontlight", &e); fake.frontlight }, |f| Box::new(f) as _),
            battery: SysfsBattery::open().map_or_else(|e| { warn("battery", &e); fake.battery }, |b| Box::new(b) as _),
            power: LogindPower::connect().map_or_else(|e| { warn("logind", &e); fake.power }, |p| Box::new(p) as _),
            wifi: NmWifi::connect().map_or_else(|e| { warn("NetworkManager", &e); fake.wifi }, |w| Box::new(w) as _),
            passcode: std::sync::Arc::new(std::sync::Mutex::new(Box::new(nib_system::PincodeRs::default()))),
        }
    }
}

/// Push current battery and light levels into the UI. Properties are only
/// written when they change, so an unchanged status costs no panel refresh.
pub fn refresh_status(ui: &AppWindow, services: &Services) {
    match services.battery.status() {
        Ok(s) => {
            set_if_changed(ui.get_battery_percent(), s.percent.into(), |v| ui.set_battery_percent(v));
            let charging = s.plugged_in && s.state != ChargeState::Full;
            set_if_changed(ui.get_battery_charging(), charging, |v| ui.set_battery_charging(v));
            set_if_changed(ui.get_battery_plugged(), s.plugged_in, |v| ui.set_battery_plugged(v));
        }
        Err(e) => eprintln!("nib-tablet: battery read failed: {e}"),
    }
    if let Ok(p) = services.frontlight.percent() {
        set_if_changed(ui.get_light_percent(), p.into(), |v| ui.set_light_percent(v));
    }
}

fn set_if_changed<T: PartialEq>(current: T, new: T, set: impl FnOnce(T)) {
    if current != new {
        set(new);
    }
}

/// Settings > Sleep & power: when to sleep, saved in the library's settings.
/// The event loop reads the choice from the UI (`UiHost::sleep_after`).
pub fn attach_power(ui: &AppWindow, library: &Rc<LibraryUi>) {
    let g = PowerUi::get(ui);
    let minutes = library.library().setting(SLEEP_SETTING).and_then(|v| v.parse::<i32>().ok()).unwrap_or(SLEEP_MINUTES);
    g.set_sleep_minutes(minutes.max(0));
    g.set_off_percent(sleep::OFF_PERCENT.into());
    let (weak, lib) = (ui.as_weak(), library.clone());
    g.on_sleep_minutes_picked(move |minutes| {
        let Some(ui) = weak.upgrade() else { return };
        PowerUi::get(&ui).set_sleep_minutes(minutes.max(0));
        if let Err(e) = lib.library().set_setting(SLEEP_SETTING, &minutes.max(0).to_string()) {
            eprintln!("nib-tablet: could not save settings: {e}");
        }
    });
}

/// Hook the light controls up and start the battery polls. Keep the returned
/// timers alive for as long as the UI.
pub fn attach(ui: &AppWindow, services: &Shared) -> [slint::Timer; 2] {
    refresh_status(ui, &services.borrow());

    let (weak, svc) = (ui.as_weak(), services.clone());
    ui.on_light_step(move |direction| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = svc.borrow_mut();
        let current = i32::from(s.frontlight.percent().unwrap_or(0));
        let next = (current + direction.signum() * LIGHT_STEP).clamp(0, 100) as u8;
        if let Err(e) = s.frontlight.set_percent(next) {
            eprintln!("nib-tablet: frontlight write failed: {e}");
        }
        ui.set_light_percent(s.frontlight.percent().unwrap_or(next).into());
    });

    let (weak, svc) = (ui.as_weak(), services.clone());
    ui.on_light_set(move |percent| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = svc.borrow_mut();
        let next = percent.clamp(0, 100) as u8;
        if let Err(e) = s.frontlight.set_percent(next) {
            eprintln!("nib-tablet: frontlight write failed: {e}");
        }
        ui.set_light_percent(s.frontlight.percent().unwrap_or(next).into());
    });

    let full = slint::Timer::default();
    let (weak, svc) = (ui.as_weak(), services.clone());
    full.start(slint::TimerMode::Repeated, BATTERY_POLL, move || {
        if let Some(ui) = weak.upgrade() {
            refresh_status(&ui, &svc.borrow());
        }
    });

    // Cable plugged/unplugged: re-read everything straight away.
    let cable = slint::Timer::default();
    let (weak, svc) = (ui.as_weak(), services.clone());
    cable.start(slint::TimerMode::Repeated, CABLE_POLL, move || {
        let Some(ui) = weak.upgrade() else { return };
        let svc = svc.borrow();
        if svc.battery.plugged_in().is_ok_and(|p| p != ui.get_battery_plugged()) {
            refresh_status(&ui, &svc);
        }
    });
    [full, cable]
}
