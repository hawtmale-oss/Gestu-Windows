#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dialogs;
mod icons;
mod inline_widget;
mod live_widget;
mod model_picker;
mod pro_checkout;
mod svg_art;
mod voice;
mod widget_spec;
mod state;
mod theme;
mod ui;

use std::sync::Arc;

use gestu_win::diagnostics::{DiagnosticsLayer, DiagnosticsLogBuffer};
use gpui_kit::{
    AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};
use tracing::info;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;

use crate::state::AppController;
use crate::theme::register_bundled_fonts;
use crate::ui::shell::GestuShell;

fn log_startup_error(msg: &str) {
    let dir = gestu_win::host::WindowsHost::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("gestu-startup.log");
    let ts = chrono::Local::now().to_rfc3339();
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write as _;
        let _ = writeln!(f, "[{ts}] {msg}");
    }
}

fn main() {
    let diagnostics = Arc::new(DiagnosticsLogBuffer::with_capacity(500));
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(DiagnosticsLayer::new((*diagnostics).clone()))
        .try_init();

    let args: Vec<String> = std::env::args().collect();
    let enable_debug = args.iter().any(|a| a == "--debug-server");
    let start_minimized = args.iter().any(|a| a == "--minimized");

    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("Gestu encountered an unexpected panic:\n{info}");
        log_startup_error(&msg);
        if !enable_debug {
            gestu_win::show_error_dialog("Gestu Crash", &msg);
        }
        prev_hook(info);
    }));

    let ctrl = match AppController::initialize(enable_debug, start_minimized, diagnostics) {
        Ok(Some(c)) => c,
        Ok(None) => {
            info!("Activated existing Gestu instance; exiting.");
            return;
        }
        Err(e) => {
            let msg = format!("Fatal Gestu initialization error: {e}");
            eprintln!("{msg}");
            log_startup_error(&msg);
            if !enable_debug {
                gestu_win::show_error_dialog("Gestu Startup Error", &msg);
            }
            std::process::exit(1);
        }
    };

    let mut geom = ctrl.load_geometry();
    geom.width = geom.width.max(900.0);
    geom.height = geom.height.max(620.0);
    crate::live_widget::set_controller(Arc::clone(&ctrl));
    crate::inline_widget::set_ui_sender(ctrl.ui_tx.clone());
    crate::inline_widget::set_data_dir(ctrl.data_dir.clone());
    let ctrl_run = Arc::clone(&ctrl);

    gpui_kit::application()
        .with_assets(crate::icons::GestuAssets)
        .run(move |cx| {
        gpui_kit::init(cx);
        register_bundled_fonts(cx);
        let sys_dark = matches!(
            cx.window_appearance(),
            gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark
        );
        let init_pal = ctrl_run.current_palette(sys_dark);
        crate::theme::sync_gpui_theme(&init_pal, cx);

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(geom.x), px(geom.y)),
                size(px(geom.width), px(geom.height)),
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Gestu".into()),
                ..Default::default()
            }),
            focus: !ctrl_run.start_minimized,
            show: !ctrl_run.start_minimized,
            app_id: Some("ca.gestu.app".into()),
            window_min_size: Some(size(px(760.0), px(520.0))),
            ..Default::default()
        };

        let c_win = Arc::clone(&ctrl_run);
        if let Err(e) = gpui_kit::open_window(opts, cx, |window, cx| {
            if !c_win.start_minimized {
                window.activate_window();
            }
            cx.new(|cx| GestuShell::new(c_win, window, cx))
        }) {
            let msg = format!("Failed to open GPUI window: {e}");
            eprintln!("{msg}");
            log_startup_error(&msg);
            if !enable_debug {
                gestu_win::show_error_dialog("Gestu Startup Error", &msg);
            }
            ctrl_run.shutdown();
            cx.quit();
        }
    });

    ctrl.shutdown();
}
