//! Window and tray lifecycle (#75, `docs/specs/launcher-ui.md` → Window and Tray):
//! the frameless main window, close-to-tray with the one first-close notice, the
//! tray icon and menu ([`tray`]), single instance, Quit and `--autostart`.
//!
//! The plugins added here are Rust-side only: capabilities grant them no
//! permission, so the webview cannot call their commands (`tests/lifecycle.rs`).

mod icon;
pub mod notice;
pub mod position;
pub mod tray;

use std::error::Error;
use std::sync::Arc;

use tauri::path::BaseDirectory;
use tauri::{
    App, AppHandle, Builder, Emitter, Manager, Runtime, WebviewUrl, WebviewWindowBuilder, Window,
    WindowEvent,
};

use crate::app::private_stage;
use crate::app::{
    CachedReleases, Desktop, Launcher, SelfUpdater, SystemDesktop, SystemUpdateHost, TRAY_EVENT,
    UPDATE_DIR,
};
use crate::contract::{
    LauncherError, ProductId, TrayAction, TrayRequest, Versioned, UMBRELLA_DISPLAY_NAME,
};
use crate::game::SystemGameHost;
use crate::install::download::Downloader;
use crate::install::extract::SevenZip;
use crate::install::preflight::SystemHost;
use crate::state::StateStore;

pub use tray::{play, quit, Model, Quit};

/// The flag the Start with Windows Run value passes (#74): start in the tray only.
pub const AUTOSTART_FLAG: &str = "--autostart";

/// Application entry point.
pub fn run() {
    let context = tauri::generate_context!();
    let private = private_stage::private();
    // A private build (#340) is its own app: enforced before anything starts.
    if let Err(e) = private_stage::check_identifier(private, &context.config().identifier) {
        eprintln!("{e}");
        std::process::exit(2);
    }
    // Staging takes the instance itself instead of forwarding to a running one.
    if private_stage::requested() {
        if let Err(code) = private_stage::exclusive(&context.config().identifier) {
            std::process::exit(code);
        }
    }
    let autostart = std::env::args().skip(1).any(|a| a == AUTOSTART_FLAG);
    let autostart = autostart && !private;
    let app = builder(tauri::Builder::default(), move |app| {
        let paths = app.path();
        let seven_zip = paths.resolve("resources/7zip/7za.exe", BaseDirectory::Resource)?;
        // A private staging build (#340) keeps all its state in its own folder,
        // apart from the personal launcher's data and the profile's D2R saves.
        let data = private_stage::data_dir(paths.app_local_data_dir()?)?;
        if private {
            let mut personal = vec![
                paths
                    .local_data_dir()?
                    .join(private_stage::PUBLIC_IDENTIFIER),
                paths.data_dir()?.join(private_stage::PUBLIC_IDENTIFIER),
            ];
            if let Ok(s) = SystemDesktop(app.handle().clone()).saved_games() {
                personal.push(s.join("Diablo II Resurrected"));
            }
            private_stage::isolated(&data, &personal)?;
        }
        // The first-close marker, toast icon and window spot live with the state.
        app.manage(notice::Dir(data.clone()));
        let launcher = Launcher::new(
            StateStore::open(&data),
            Box::new(CachedReleases::default()),
            Downloader::new(),
            SevenZip::bundled(&seven_zip)?,
            Box::new(SystemHost),
            Box::new(SystemGameHost),
            Box::new(SystemDesktop(app.handle().clone())),
        );
        let launcher = Arc::new(launcher);
        // Single instance already holds: the private launcher cannot run meanwhile.
        if private_stage::requested() {
            std::process::exit(private_stage::run(&launcher, &data));
        }
        app.manage(Arc::clone(&launcher));
        // A private build never self-updates (no updater plugin either).
        // Downloads stay in app data, never under D2R. Checks start from the webview.
        app.manage(Arc::new(SelfUpdater::new(
            data.join(UPDATE_DIR),
            app.package_info().version.to_string(),
            Box::new(SystemUpdateHost),
        )));
        // Optional Project account (#327): the session is sealed in per-user app data.
        // Unconfirmed sign-outs live apart from it and are retried in the background (#334).
        let desktop = SystemDesktop(app.handle().clone());
        let saved_games = desktop.saved_games().ok();
        let saved_games_known = saved_games.is_some();
        let account_dir = data.join("account");
        let account = crate::account::Account::new(
            crate::account::Service::production(),
            Box::new(crate::account::DpapiFile(account_dir.join("session.bin"))),
            Box::new(crate::account::DpapiFile(account_dir.join("logout.bin"))),
            Box::new(move |url| desktop.open_link(url)),
        )
        // The last signed grants (#432), for starts without a connection.
        .with_grants(
            account_dir.join("grants.json"),
            Box::new(crate::account::CngKey(crate::account::DEVICE_KEY.into())),
        );
        account.start_revocations();
        let account = Arc::new(account);
        app.manage(Arc::clone(&account));
        // Alpha League sync (#329) and Play (#330): inert unless this build pins a
        // season and has the account service.
        let (events, log_dir) = (app.handle().clone(), data.clone());
        let sync = Arc::new(crate::alpha::sync::AlphaSync::new(
            data.join("alpha"),
            saved_games
                .unwrap_or_default()
                .join("Diablo II Resurrected")
                .join("mods")
                .join(crate::alpha::ALPHA_FOLDER),
            crate::alpha::sync::SEASON
                .filter(|_| crate::account::SERVICE_URL.is_some())
                .filter(|_| saved_games_known)
                .map(str::to_owned),
            Box::new(move || {
                let _ = events.emit(crate::app::STATE_EVENT, Versioned::new(()));
            }),
            // Not `Launcher::log`: that takes the state lock, and this runs under
            // the sync lock.
            Box::new(move |line| crate::state::log::append(&log_dir, line)),
        ));
        app.manage(Arc::clone(&sync));
        launcher.run_alpha_sync(Arc::clone(&account), sync);
        let handle = app.handle().clone();
        std::thread::spawn(move || launcher.start_up(&handle));
        // Built hidden on autostart, so the frontend is listening when the tray
        // first opens it (tray requests are emitted right after showing).
        let (width, height) = window_size(app.primary_monitor().ok().flatten().map(|m| {
            (
                f64::from(m.work_area().size.width) / m.scale_factor(),
                f64::from(m.work_area().size.height) / m.scale_factor(),
            )
        }));
        let mut window = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
            .title(UMBRELLA_DISPLAY_NAME)
            .decorations(false)
            .inner_size(width, height)
            // Centred on the primary monitor (#174) unless the last spot is still
            // on a connected monitor (#188, [`position`]).
            .center()
            // A fixed size, like the Riot Client (#203): not resizable, so no maximise either (#135).
            .resizable(false)
            .maximizable(false)
            // Built hidden and shown after the move, so it never flashes centred.
            .visible(false)
            // No Ctrl+zoom by keys, wheel or pinch (#185); the layout has fixed sizes.
            .zoom_hotkeys_enabled(false);
        if private {
            // WebView2 storage stays in the private data folder too.
            window = window.data_directory(data.join("webview"));
        }
        let window = window.build()?;
        position::restore(&window);
        #[cfg(windows)]
        refresh_shell_icons(&data);
        #[cfg(all(windows, not(debug_assertions)))]
        disable_browser_accelerator_keys(app);
        if !autostart {
            window.show()?;
        }
        tray::start(app.handle())?;
        Ok(())
    });
    // Launcher self-update (#88): key and endpoint from tauri.conf.json only. Added
    // here, after single instance, because it needs that config to start. Never in
    // a private build (#340).
    let app = if private {
        app
    } else {
        app.plugin(tauri_plugin_updater::Builder::new().build())
    };
    app.run(context).expect("launcher failed to start");
}

/// The fixed logical window size (#203): 1600x900, or 1280x720 when the primary
/// monitor's work area (logical) is smaller than that or unknown.
fn window_size(work_area: Option<(f64, f64)>) -> (f64, f64) {
    match work_area {
        Some((w, h)) if w >= 1600.0 && h >= 900.0 => (1600.0, 900.0),
        _ => (1280.0, 720.0),
    }
}

/// Tells Windows once that the app icon changed (#436): it caches icons by path, so
/// shortcuts would keep the pre-0.3.0 icon after an update. Not in the installer,
/// because Windows ignores this call from a 32-bit process.
#[cfg(windows)]
fn refresh_shell_icons(data: &std::path::Path) {
    #[link(name = "shell32")]
    extern "system" {
        fn SHChangeNotify(
            event: i32,
            flags: u32,
            item1: *const std::ffi::c_void,
            item2: *const std::ffi::c_void,
        );
    }
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
    if std::fs::File::create_new(data.join("swirl-icon-refreshed")).is_ok() {
        // SAFETY: this event takes no items.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, 0, std::ptr::null(), std::ptr::null()) };
    }
}

/// Release builds turn off WebView2's browser keys (#185): F5/Ctrl+R reload, Ctrl+P,
/// Ctrl+F, Ctrl+S, Ctrl+U and the devtools keys. Tauri has no option for this, so it
/// goes through the WebView2 settings. Copy, paste and other editing keys still work.
#[cfg(all(windows, not(debug_assertions)))]
fn disable_browser_accelerator_keys(app: &App) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Settings3;
    use windows_core::Interface;
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let result = window.with_webview(|webview| unsafe {
        let set = || -> windows_core::Result<()> {
            let settings = webview.controller().CoreWebView2()?.Settings()?;
            settings
                .cast::<ICoreWebView2Settings3>()?
                .SetAreBrowserAcceleratorKeysEnabled(false)
        };
        if let Err(e) = set() {
            eprintln!("could not turn off WebView2 browser keys: {e}");
        }
    });
    if let Err(e) = result {
        eprintln!("could not reach the WebView2 settings: {e}");
    }
}

/// The app builder. Single instance is the first plugin: a second launch focuses
/// the first window and exits during plugin setup, before `setup` runs, so it never
/// constructs a [`Launcher`] or takes the operation lock.
pub fn builder<R: Runtime>(
    builder: Builder<R>,
    setup: impl FnOnce(&mut App<R>) -> Result<(), Box<dyn Error>> + Send + 'static,
) -> Builder<R> {
    // A staging process (#340) already holds the instance mutex itself: it never
    // forwards to a running launcher, which would end it with exit code 0.
    let builder = if private_stage::requested() {
        builder
    } else {
        builder.plugin(tauri_plugin_single_instance::init(|app, args, _| {
            // A second instance started by Windows at sign-in stays in the tray.
            if !args.iter().any(|a| a == AUTOSTART_FLAG) {
                show_main(app)
            }
        }))
    };
    plugins(builder)
        .invoke_handler(crate::app::invoke_handler())
        .on_window_event(hide_on_close)
        .setup(setup)
}

/// The Rust-side plugins besides single instance.
pub fn plugins<R: Runtime>(builder: Builder<R>) -> Builder<R> {
    builder
        // Folder picker for choose_game_location (#60).
        .plugin(tauri_plugin_dialog::init())
}

/// Shows, restores and focuses the main window. Never hides it.
pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Shows the window, then asks the frontend for `action` on `product_id`.
fn request<R: Runtime>(
    app: &AppHandle<R>,
    action: TrayAction,
    product_id: &ProductId,
    error: Option<LauncherError>,
) {
    show_main(app);
    let request = TrayRequest {
        action,
        product_id: product_id.clone(),
        error,
    };
    let _ = app.emit(TRAY_EVENT, Versioned::new(request));
}

/// Closing the main window hides it to the tray.
fn hide_on_close<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { api, .. } = event {
        if window.label() == "main" {
            api.prevent_close();
            position::save(window.app_handle());
            let _ = window.hide();
            notice::on_close(window.app_handle());
        }
    }
}

#[cfg(test)]
mod window_size_tests {
    use super::window_size;

    #[test]
    fn large_work_area_gets_1600x900() {
        assert_eq!(window_size(Some((1920.0, 1040.0))), (1600.0, 900.0));
        assert_eq!(window_size(Some((1600.0, 900.0))), (1600.0, 900.0));
    }

    #[test]
    fn smaller_or_unknown_work_area_gets_1280x720() {
        assert_eq!(window_size(Some((1536.0, 824.0))), (1280.0, 720.0));
        assert_eq!(window_size(Some((1700.0, 860.0))), (1280.0, 720.0));
        assert_eq!(window_size(None), (1280.0, 720.0));
    }
}
