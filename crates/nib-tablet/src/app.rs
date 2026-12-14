//! Wiring between the Slint UI and the Rust side: the window, the system
//! services, the library, and the running apps (`apps/`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use slint::{Global as _, SharedString};

use crate::apps::{self, App};
use crate::clock;
use crate::calls::Cloud;
use crate::cloud;
use crate::cloud_ui;
use crate::geom::DirtyRect;
use crate::library_ui::{self, LibraryUi};
use crate::passcode_ui;
use crate::platform::SCALE_FACTOR;
use crate::services::{self, Services, Shared};
use crate::store::Library;
use crate::sync_ui::{self, SyncUi};
use crate::update_ui;
use crate::wifi_ui;

slint::include_modules!();

/// What the event loop needs from the UI.
pub struct UiHost {
    pub ui: AppWindow,
    pub services: Shared,
    pub library: Rc<LibraryUi>,
    /// The nib server, as the signed-in tablet (`cloud.rs`). Apps reach it as
    /// `AppCx::cloud`.
    #[allow(dead_code)]
    pub cloud: Rc<Cloud>,
    /// The library's sync with the server (`sync_ui.rs`).
    pub sync: Rc<SyncUi>,
    /// The running apps, in `apps::APPS` order.
    pub apps: RefCell<Vec<Box<dyn App>>>,
    /// The passcode asked for on waking (`wake_lock.rs`).
    pub wake_lock: Rc<RefCell<crate::wake_lock::WakeLock>>,
    sleep: Rc<Cell<bool>>,
    refresh: Rc<Cell<bool>>,
    restart: Rc<Cell<bool>>,
    _timers: [slint::Timer; 4],
    /// Settings > Sync & account's tick (the screenshots stop it to stage states).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) account_timer: slint::Timer,
}

/// A rect in logical pixels, grown to whole panel pixels.
fn logical_rect(x: f32, y: f32, w: f32, h: f32) -> DirtyRect {
    if w <= 0.0 || h <= 0.0 {
        return DirtyRect::default();
    }
    let s = SCALE_FACTOR;
    let (x, y, w, h) = (x * s, y * s, w * s, h * s);
    DirtyRect::from_bounds(x.floor(), y.floor(), (x + w).ceil(), (y + h).ceil())
}

impl UiHost {
    /// The shown app's ink area in panel pixels; empty while no app that
    /// inks is showing, or it is covered (sidebar, quick panel, sleep screen).
    pub fn canvas(&self) -> DirtyRect {
        if !self.ui.get_canvas_live() {
            return DirtyRect::default();
        }
        self.canvas_geometry()
    }

    /// Top-left of the ink area in panel pixels, live or not. Saved ink is
    /// stored relative to it.
    pub fn canvas_origin(&self) -> (f32, f32) {
        let c = self.canvas_geometry();
        (c.x as f32, c.y as f32)
    }

    /// The app's chrome over its canvas that ink must not cover (the
    /// notebook's tool strip), in panel pixels.
    pub fn ink_hole(&self) -> DirtyRect {
        let ui = &self.ui;
        logical_rect(ui.get_ink_hole_x(), ui.get_ink_hole_y(), ui.get_ink_hole_width(), ui.get_ink_hole_height())
    }

    /// Where the shown passcode dots are, in panel pixels (empty when none
    /// show): changes there go out with the fast waveform.
    pub fn fast_area(&self) -> DirtyRect {
        let ui = &self.ui;
        logical_rect(ui.get_fast_x(), ui.get_fast_y(), ui.get_fast_width(), ui.get_fast_height())
    }

    /// That chrome and its open flyout (empty when closed).
    pub fn ink_holes(&self) -> [DirtyRect; 2] {
        let ui = &self.ui;
        let flyout = logical_rect(ui.get_flyout_hole_x(), ui.get_flyout_hole_y(), ui.get_flyout_hole_width(), ui.get_flyout_hole_height());
        [self.ink_hole(), flyout]
    }

    /// The canvas size in panel pixels.
    pub fn canvas_size(&self) -> (u32, u32) {
        let c = self.canvas_geometry();
        (c.w, c.h)
    }

    fn canvas_geometry(&self) -> DirtyRect {
        let s = SCALE_FACTOR;
        let (x, y) = (self.ui.get_canvas_x() * s, self.ui.get_canvas_y() * s);
        let (w, h) = (self.ui.get_canvas_width() * s, self.ui.get_canvas_height() * s);
        // Shrink to whole pixels inside the border so ink never covers it.
        DirtyRect::from_bounds(x.ceil(), y.ceil(), (x + w).floor(), (y + h).floor())
    }

    /// True once after the user tapped Sleep.
    pub fn take_sleep_request(&self) -> bool {
        self.sleep.replace(false)
    }

    /// How long without input before sleeping (Settings > Sleep & power);
    /// `None`: never.
    pub fn sleep_after(&self) -> Option<std::time::Duration> {
        let minutes = PowerUi::get(&self.ui).get_sleep_minutes();
        (minutes > 0).then(|| std::time::Duration::from_secs(minutes as u64 * 60))
    }

    /// True once an update is installed and nib should restart into it.
    pub fn take_restart_request(&self) -> bool {
        self.restart.replace(false)
    }

    /// True once after the user asked for a full-screen refresh.
    pub fn take_refresh_request(&self) -> bool {
        self.refresh.replace(false)
    }

    /// Re-read battery and light into the status bar.
    pub fn refresh_status(&self) {
        services::refresh_status(&self.ui, &self.services.borrow());
    }

    /// The id of the app whose page shows, if one does.
    pub fn shown_app(&self) -> Option<SharedString> {
        (self.ui.get_page() == Page::App).then(|| self.ui.get_app())
    }
}

/// Create the main window, hook up its callbacks and start the apps.
pub fn build(backend: &str, services: Services, library: Library) -> Result<UiHost, slint::PlatformError> {
    let ui = AppWindow::new()?;
    ui.set_backend(backend.into());
    let flag = || Rc::new(Cell::new(false));
    let (sleep, refresh, restart) = (flag(), flag(), flag());
    let f = sleep.clone();
    ui.on_sleep_now(move || f.set(true));
    let f = refresh.clone();
    ui.on_full_refresh(move || f.set(true));
    let services = Rc::new(RefCell::new(services));
    let [full, cable] = services::attach(&ui, &services);
    let clock = clock::attach(&ui);
    let wifi = wifi_ui::attach(&ui, &services);
    passcode_ui::attach(&ui, services.borrow().passcode.clone());
    let wake_lock = crate::wake_lock::attach(&ui, services.borrow().passcode.clone());
    let other = |e: std::io::Error| slint::PlatformError::Other(e.to_string());
    let account = library.resolve(cloud::FILE).map_err(other)?;
    let root = library.resolve("").map_err(other)?;
    let cloud = Cloud::start(&cloud::Account::load(&account));
    let library = library_ui::attach(&ui, library);
    crate::storage_ui::attach(&ui, &library);
    services::attach_power(&ui, &library);
    let sync = sync_ui::attach(&ui, library.clone(), root, cloud_ui::LABEL);
    let account = cloud_ui::attach(&ui, account, cloud.clone(), sync.clone());
    update_ui::attach(&ui, cloud.clone(), restart.clone());
    let apps = RefCell::new(apps::APPS.iter().map(|a| (a.start)(&ui, &library)).collect());
    Ok(UiHost { ui, services, library, cloud, sync, apps, wake_lock, sleep, refresh, restart, _timers: [full, cable, clock, wifi], account_timer: account })
}
