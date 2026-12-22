#![cfg_attr(
    any(not(debug_assertions), feature = "portable-preview"),
    windows_subsystem = "windows"
)]

mod browser_pane;
mod chrome_cdp;
#[cfg(test)]
mod control_bench;
mod dialogs;
mod hugging_face;
mod icons;
mod inline_widget;
mod live_widget;
mod local_slot;
mod market_survey;
mod mobile_server;
mod model_picker;
mod personal_sync;
mod pro_checkout;
#[cfg(test)]
mod project_memory;
mod provider;
mod relay_client;
mod state;
mod subscription_auth_flow;
mod svg_art;
mod theme;
mod turn_runtime;
mod ui;
mod vision;
mod voice;
mod widget_spec;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gestu_win::diagnostics::{DiagnosticsLayer, DiagnosticsLogBuffer};
use gpui_kit::{
    AppContext as _, Bounds, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};
use tracing::info;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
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
        let _ = writeln!(f, "[{ts}] {msg}");
    }
}

/// Directory holding the persistent (file) tracing logs, next to
/// `gestu-startup.log` in the same data dir `log_startup_error` uses.
fn log_dir() -> PathBuf {
    gestu_win::host::WindowsHost::data_dir().join("logs")
}

fn today_string() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// Daily-rotated log file: `<data_dir>/logs/gestu-<YYYY-MM-DD>.log`.
fn daily_log_path(dir: &Path, date: &str) -> PathBuf {
    dir.join(format!("gestu-{date}.log"))
}

fn open_daily_log(dir: &Path, date: &str) -> Option<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(daily_log_path(dir, date))
        .ok()
}

/// Append `msg` (plus a trailing newline if missing) to today's log file.
/// Opens a fresh handle rather than going through the tracing writer, so
/// the panic hook can call this even if a panic happened mid-write.
fn append_to_daily_log(msg: &str) {
    let dir = log_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Some(mut f) = open_daily_log(&dir, &today_string()) {
        let _ = f.write_all(msg.as_bytes());
        if !msg.ends_with('\n') {
            let _ = f.write_all(b"\n");
        }
    }
}

struct DailyLogState {
    dir: PathBuf,
    date: String,
    file: Option<std::fs::File>,
}

/// `MakeWriter` appending tracing output to today's `gestu-<date>.log`,
/// rolling to a new file when the local date changes. Hand-rolled on std
/// only: `tracing-appender` is not in the dependency graph (checked
/// Cargo.lock), so no new dependency is introduced. Writes go straight to
/// the `File` (no buffer), so records survive a crash; failures to open
/// the file degrade to discarding output instead of ever blocking/panicking
/// the caller.
#[derive(Clone)]
struct DailyLogWriter(Arc<Mutex<DailyLogState>>);

impl DailyLogWriter {
    fn new(dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let date = today_string();
        let file = open_daily_log(&dir, &date);
        Self(Arc::new(Mutex::new(DailyLogState { dir, date, file })))
    }
}

struct DailyLogWriterGuard {
    inner: Arc<Mutex<DailyLogState>>,
}

impl std::io::Write for DailyLogWriterGuard {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let today = today_string();
        if today != state.date {
            state.file = open_daily_log(&state.dir, &today);
            state.date = today;
        }
        match &mut state.file {
            Some(file) => file.write(buf),
            None => Ok(buf.len()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match &mut state.file {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

impl<'a> MakeWriter<'a> for DailyLogWriter {
    type Writer = DailyLogWriterGuard;

    fn make_writer(&'a self) -> Self::Writer {
        DailyLogWriterGuard {
            inner: Arc::clone(&self.0),
        }
    }
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let first_arg = args.next();
    if first_arg.as_deref()
        == Some(std::ffi::OsStr::new(
            gestu_tools::elevated_broker::BROKER_ARG,
        ))
    {
        let handshake_path = PathBuf::from(args.next().unwrap_or_default());
        std::process::exit(
            gestu_tools::elevated_broker::run_broker_from_handshake_path(&handshake_path),
        );
    }
    // Run native inference outside the UI process. Check this before startup,
    // single-instance activation, background work or opening the user profile.
    if first_arg.as_deref() == Some(std::ffi::OsStr::new(gestu_win::speech::WORKER_ARG)) {
        let mode = args.next().unwrap_or_default();
        let mode_str = mode.to_string_lossy().into_owned();
        let root = PathBuf::from(args.next().unwrap_or_default());
        let result = match mode_str.as_str() {
            "listen" | "voice-chat" | "hands-free" => {
                let pause_timeout_secs = args
                    .next()
                    .and_then(|s| s.to_string_lossy().parse::<f32>().ok())
                    .filter(|s| s.is_finite())
                    .unwrap_or(1.6)
                    .clamp(0.7, 3.5);
                let asr_model_id = args
                    .next()
                    .map(|s| s.to_string_lossy().into_owned())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        gestu_win::speech::asr_catalog::DEFAULT_ASR_MODEL_ID.to_string()
                    });
                let device_name = args
                    .next()
                    .map(|s| s.to_string_lossy().into_owned())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let opts = gestu_win::speech::ListenOptions {
                    device_name,
                    asr_model_id,
                    pause_timeout_secs,
                };
                gestu_win::speech::run_listen_with_options(&mode_str, &root, &opts)
            }
            _ => {
                let speed = args
                    .next()
                    .and_then(|s| s.to_string_lossy().parse::<f32>().ok())
                    .filter(|s| s.is_finite())
                    .unwrap_or(1.0);
                let selection_key = args
                    .next()
                    .map(|s| s.to_string_lossy().into_owned())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        gestu_win::speech::catalog::default_voice().selection_key(0)
                    });
                let default_tuning = gestu_win::speech::catalog::resolve_selection(&selection_key)
                    .voice
                    .default_tuning;
                let noise_scale = args
                    .next()
                    .and_then(|s| s.to_string_lossy().parse::<f32>().ok())
                    .filter(|s| s.is_finite())
                    .unwrap_or(default_tuning.noise_scale);
                let noise_scale_w = args
                    .next()
                    .and_then(|s| s.to_string_lossy().parse::<f32>().ok())
                    .filter(|s| s.is_finite())
                    .unwrap_or(default_tuning.noise_scale_w);
                let silence_scale = args
                    .next()
                    .and_then(|s| s.to_string_lossy().parse::<f32>().ok())
                    .filter(|s| s.is_finite())
                    .unwrap_or(default_tuning.silence_scale);
                let opts = gestu_win::speech::SpeakOptions {
                    selection_key,
                    speed,
                    tuning: gestu_win::speech::catalog::SherpaTuning {
                        noise_scale,
                        noise_scale_w,
                        silence_scale,
                    }
                    .clamped(),
                };
                gestu_win::speech::run_with_options(&mode_str, &root, &opts)
            }
        };
        if let Err(error) = result {
            println!("ERROR:{error}");
            std::process::exit(1);
        }
        return;
    }
    let diagnostics = Arc::new(DiagnosticsLogBuffer::with_capacity(500));
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    // The stdout fmt layer is dead text in release (`windows_subsystem`),
    // so also write to a persistent daily file under the data dir. The
    // in-memory diagnostics ring remains the live in-app view.
    let file_writer = DailyLogWriter::new(log_dir());
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(file_writer)
                .with_ansi(false),
        )
        .with(DiagnosticsLayer::new((*diagnostics).clone()))
        .try_init();

    let args: Vec<String> = std::env::args().collect();
    let enable_debug = args.iter().any(|a| a == "--debug-server");
    let start_minimized = args.iter().any(|a| a == "--minimized");

    let prev_hook = std::panic::take_hook();
    let diagnostics_for_panic = Arc::clone(&diagnostics);
    std::panic::set_hook(Box::new(move |info| {
        let msg = format!("Gestu encountered an unexpected panic:\n{info}");
        log_startup_error(&msg);
        // Flush the in-memory ring into the persistent log so the events
        // leading up to the panic survive process exit. The buffer API
        // (`export_text`) is already public in gestu-win.
        let dump = diagnostics_for_panic.export_text();
        if !dump.is_empty() {
            append_to_daily_log(&format!(
                "--- diagnostics ring buffer flush on panic ---\n{dump}"
            ));
        }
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

    let repaired_shortcuts = gestu_win::chrome::repair_stale_msi_shortcut_icons();
    if repaired_shortcuts > 0 {
        info!(
            repaired_shortcuts,
            "Repaired stale MSI shortcut icon(s) pointing to removed installer cache"
        );
    }

    use gestu_win::host::WindowGeometry;
    let geom = ctrl.load_geometry();
    crate::live_widget::set_controller(Arc::clone(&ctrl));
    crate::inline_widget::set_ui_sender(ctrl.ui_tx.clone());
    crate::inline_widget::set_data_dir(ctrl.data_dir.clone());
    crate::browser_pane::set_ui_sender(ctrl.ui_tx.clone());
    crate::browser_pane::set_data_dir(ctrl.data_dir.clone());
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
                    title: Some(
                        if cfg!(feature = "project-lab") {
                            "Gestu Desktop Lab"
                        } else {
                            "Gestu"
                        }
                        .into(),
                    ),
                    ..Default::default()
                }),
                focus: !ctrl_run.start_minimized,
                show: !ctrl_run.start_minimized,
                app_id: Some("ca.gestu.app".into()),
                window_min_size: Some(size(
                    px(WindowGeometry::MIN_WIDTH),
                    px(WindowGeometry::MIN_HEIGHT),
                )),
                ..Default::default()
            };

            let c_win = Arc::clone(&ctrl_run);
            if let Err(e) = gpui_kit::open_window(opts, cx, |window, cx| {
                if let Ok(wh) = raw_window_handle::HasWindowHandle::window_handle(window)
                    && let raw_window_handle::RawWindowHandle::Win32(h) = wh.as_raw()
                {
                    gestu_win::chrome::apply_window_icon(h.hwnd.get());
                }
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
