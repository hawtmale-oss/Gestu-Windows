//! Settings Section 4: Local AI (Local Models & Model-Scoped Supporting Engines).
//!
//! Only displays engine options that actually apply to the currently selected local model's
//! architecture and supporting binary (GGUF -> llama-server, Basalt / delegated custom arch ->
//! basalt.exe, SafeTensors -> SafeTensors runtime).

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use gestu_llm::local_engines::{
    SafeTensorsRuntime, discover_safetensors_runtime, find_basalt_executable,
};
use gestu_llm::local_llama::{
    LlamaRuntimeBackend, LocalEngineState, LocalEngineStatusSnapshot, detect_lan_ipv4,
    find_llama_server_executable, generate_lan_api_key, install_latest_llama_server,
    probe_llama_server_build, recommended_llama_runtime_backend,
};
use gestu_llm::local_models::{
    LocalModelFormat, find_sibling_basalt_pack, parse_safetensors_config,
    requires_basalt_delegation,
};
use gestu_llm::{HardwareAdvisor, HardwareTier};
use gestu_storage::models::LocalEngineLaunchConfig;
use gpui_kit::component::input::Input;
use gpui_kit::{
    Div, FontWeight, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::turn_runtime::{read_recover, write_recover};
use crate::ui::tokens::{GestuRadius, page_header};

use super::SettingsInputs;
use super::components::{
    BadgeTone, action_pill_icon, card_header, chip_pill, field_label, format_bytes,
    settings_card_with, status_badge, themed_input_box, toggle_row,
};
use super::rail::section_meta;
use super::search::card_ids;

/// Effective supporting engine required by the currently selected local model file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelectedLocalEngine {
    None,
    Gguf,
    Basalt,
    SafeTensors,
}

fn resolve_selected_engine(
    selected_path: Option<&Path>,
    selected_format: Option<LocalModelFormat>,
) -> SelectedLocalEngine {
    let fmt = selected_path
        .and_then(LocalModelFormat::detect_from_path)
        .or(selected_format);
    match fmt {
        None => SelectedLocalEngine::None,
        Some(LocalModelFormat::Gguf) => SelectedLocalEngine::Gguf,
        Some(LocalModelFormat::Basalt) => SelectedLocalEngine::Basalt,
        Some(LocalModelFormat::SafeTensors) => {
            if let Some(dir) = selected_path {
                let meta = parse_safetensors_config(&dir.join("config.json")).unwrap_or_default();
                if requires_basalt_delegation(&meta) {
                    return SelectedLocalEngine::Basalt;
                }
            }
            SelectedLocalEngine::SafeTensors
        }
    }
}

/// Cached runtime binary detection snapshot so we never shell/probe disk every render frame.
#[derive(Debug, Clone)]
pub struct LocalEngineProbeSnapshot {
    pub probed_at: Instant,
    pub llama_exe: Option<PathBuf>,
    pub llama_build: Option<u32>,
    pub basalt_exe: Option<PathBuf>,
    pub safetensors_runtime: Option<SafeTensorsRuntime>,
    pub lan_ip: Option<String>,
    pub recommended_backend: LlamaRuntimeBackend,
}

impl LocalEngineProbeSnapshot {
    pub fn probe(ctrl: &AppController) -> Self {
        let cfg = ctrl.settings.local_engine_launch_config();
        let basalt_cfg = ctrl.settings.basalt_exe_path();
        let st_cfg = ctrl.settings.safetensors_runtime_cmd();

        let extra_dirs: Vec<PathBuf> = cfg.model_folders.iter().map(PathBuf::from).collect();
        let selected = ctrl.selected_local_model_path();

        let llama_exe = find_llama_server_executable(
            if cfg.server_exe_path.trim().is_empty() {
                None
            } else {
                Some(cfg.server_exe_path.as_str())
            },
            selected.as_deref(),
            &extra_dirs,
        );
        let basalt_exe = find_basalt_executable(
            if basalt_cfg.trim().is_empty() {
                None
            } else {
                Some(basalt_cfg.as_str())
            },
            &extra_dirs,
        );
        let safetensors_runtime = discover_safetensors_runtime(
            if st_cfg.trim().is_empty() {
                None
            } else {
                Some(st_cfg.as_str())
            },
            &extra_dirs,
        );

        let llama_build = llama_exe.as_deref().and_then(probe_llama_server_build);
        Self {
            probed_at: Instant::now(),
            llama_exe,
            llama_build,
            basalt_exe,
            safetensors_runtime,
            lan_ip: detect_lan_ipv4(),
            recommended_backend: recommended_llama_runtime_backend(),
        }
    }
}

fn get_or_refresh_probe(
    ctrl: &Arc<AppController>,
    inputs: &SettingsInputs,
) -> LocalEngineProbeSnapshot {
    static PROBE_IN_FLIGHT: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    let cached = read_recover(&inputs.local_engine_probe).clone();
    if let Some(snap) = &cached
        && snap.probed_at.elapsed() < Duration::from_secs(20)
    {
        return snap.clone();
    }

    // Never block the GPUI paint thread walking filesystem / probing binaries; refresh on a
    // background thread and push a single UI refresh when ready.
    if !PROBE_IN_FLIGHT.swap(true, std::sync::atomic::Ordering::AcqRel) {
        let ctrl_bg = Arc::clone(ctrl);
        let probe_slot = Arc::clone(&inputs.local_engine_probe);
        std::thread::spawn(move || {
            let fresh = LocalEngineProbeSnapshot::probe(&ctrl_bg);
            *write_recover(&probe_slot) = Some(fresh);
            PROBE_IN_FLIGHT.store(false, std::sync::atomic::Ordering::Release);
            let _ = ctrl_bg.ui_tx.send(UiNotification::Refresh);
        });
    }

    cached.unwrap_or_else(|| LocalEngineProbeSnapshot {
        probed_at: Instant::now() - Duration::from_secs(25),
        llama_exe: None,
        llama_build: None,
        basalt_exe: None,
        safetensors_runtime: None,
        lan_ip: None,
        recommended_backend: LlamaRuntimeBackend::Vulkan,
    })
}

pub(super) struct ModelFitPreview {
    path: Option<PathBuf>,
    report: Option<String>,
}

impl ModelFitPreview {
    fn text(&self) -> String {
        self.report
            .clone()
            .unwrap_or_else(|| "Checking available memory…".into())
    }

    fn request(ctrl: &AppController, fit: &Arc<RwLock<Option<Self>>>, path: Option<PathBuf>) {
        let mut state = write_recover(fit);
        if state.as_ref().is_some_and(|p| p.report.is_none()) {
            return;
        }
        *state = Some(Self {
            path: path.clone(),
            report: None,
        });
        drop(state);
        let fit = fit.clone();
        let engine = ctrl.local_llama.clone();
        let tx = ctrl.ui_tx.clone();
        ctrl.runtime.spawn(async move {
            let result = match &path {
                Some(p) => engine.check_fit(p.clone()).await,
                None => engine.memory_snapshot().await,
            }
            .unwrap_or_else(|e| format!("Estimate unavailable. {e}"));
            let time = chrono::Local::now().format("%H:%M:%S").to_string();
            *write_recover(&fit) = Some(Self {
                path,
                report: Some(format!("Last check {time} · {result}")),
            });
            let _ = tx.send(UiNotification::Refresh);
        });
    }
}

pub(super) struct HardwareReportPreview {
    probed_at: Instant,
    in_flight: bool,
    report: Option<Result<HardwareAdvisor, String>>,
    checked_time: Option<String>,
}

impl HardwareReportPreview {
    fn ensure_or_refresh(
        ctrl: &AppController,
        slot: &Arc<RwLock<Option<Self>>>,
        force: bool,
    ) -> Option<(
        Option<Result<HardwareAdvisor, String>>,
        Option<String>,
        bool,
    )> {
        let should_spawn = {
            let mut guard = write_recover(slot);
            match guard.as_mut() {
                Some(existing) if existing.in_flight => false,
                Some(existing)
                    if !force && existing.probed_at.elapsed() < Duration::from_secs(60) =>
                {
                    false
                }
                Some(existing) => {
                    existing.in_flight = true;
                    true
                }
                None => {
                    *guard = Some(Self {
                        probed_at: Instant::now(),
                        in_flight: true,
                        report: None,
                        checked_time: None,
                    });
                    true
                }
            }
        };

        if should_spawn {
            let slot_bg = slot.clone();
            let engine = ctrl.local_llama.clone();
            let tx = ctrl.ui_tx.clone();
            ctrl.runtime.spawn(async move {
                let res = engine.hardware_advisor().await;
                let time = chrono::Local::now().format("%H:%M:%S").to_string();
                *write_recover(&slot_bg) = Some(Self {
                    probed_at: Instant::now(),
                    in_flight: false,
                    report: Some(res),
                    checked_time: Some(time),
                });
                let _ = tx.send(UiNotification::Refresh);
            });
        }

        read_recover(slot)
            .as_ref()
            .map(|p| (p.report.clone(), p.checked_time.clone(), p.in_flight))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocalSection {
    Session,
    Voice,
    Hub,
    Models,
    Hardware,
    Engines,
}

fn local_sections(has_chat: bool, has_session: bool) -> Vec<LocalSection> {
    use LocalSection::*;
    let mut sections = Vec::new();
    if has_session {
        sections.push(Session);
    }
    if has_chat {
        sections.extend([Models, Engines, Hub]);
    } else {
        sections.extend([Hub, Models, Engines]);
    }
    // The hardware report expands after its probe completes. Keep the
    // voice chooser above it so a search jump survives that layout change.
    sections.extend([Voice, Hardware]);
    sections
}

fn can_unload(state: LocalEngineState) -> bool {
    state == LocalEngineState::Ready
}

#[cfg(test)]
mod first_use_tests {
    use super::*;
    use LocalSection::*;

    #[test]
    fn fresh_local_setup_offers_chat_download_and_import_first() {
        let fresh = local_sections(false, false);
        assert_eq!(&fresh[..2], [Hub, Models]);
        assert!(!fresh.contains(&Session));
        let loaded = local_sections(true, true);
        assert!(loaded.contains(&Voice) && loaded.contains(&Session) && loaded.contains(&Engines));
    }

    #[test]
    fn voice_chooser_stays_above_async_hardware_results() {
        for has_chat in [false, true] {
            for has_session in [false, true] {
                let sections = local_sections(has_chat, has_session);
                let position = |key| sections.iter().position(|&s| s == key).unwrap();
                assert!(position(Voice) < position(Hardware));
                assert!(position(Hub) < position(Voice));
                assert!(position(Models) < position(Voice));
            }
        }
    }

    #[test]
    fn empty_engines_do_not_offer_to_unload() {
        assert!(!can_unload(LocalEngineState::Uninitialized));
        assert!(!can_unload(LocalEngineState::Error));
        assert!(can_unload(LocalEngineState::Ready));
    }
}

pub fn render_local_ai(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::LocalAi);
    let models = ctrl.list_local_gguf_models();
    let cfg = ctrl.settings.local_engine_launch_config();
    let selected_path = ctrl.selected_local_model_path();

    let matched_model = models
        .iter()
        .find(|m| match (&selected_path, &m.file_path) {
            (Some(sel), Some(p)) => {
                sel == p || std::fs::canonicalize(sel).ok() == std::fs::canonicalize(p).ok()
            }
            _ => !cfg.selected_local_model_id.is_empty() && cfg.selected_local_model_id == m.id,
        });
    let selected_format = matched_model.map(|m| LocalModelFormat::from_str_lossy(&m.format));
    let selected_label = matched_model.map(|m| m.display_name.clone()).or_else(|| {
        selected_path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .map(str::to_string)
    });
    let effective_engine = resolve_selected_engine(selected_path.as_deref(), selected_format);

    let has_session = selected_path.is_some()
        || ctrl.local_voice_selected()
        || ctrl.local_load_issue().is_some()
        || ctrl.local_load_elapsed().is_some()
        || can_unload(ctrl.local_llama.status_snapshot().state);
    let sections = local_sections(selected_path.is_some(), has_session);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        .children(sections.into_iter().map(|section| match section {
            LocalSection::Session => local_session(ctrl, palette, selected_path.as_deref()),
            LocalSection::Voice => voice_model_card(ctrl, palette, inputs, &models),
            LocalSection::Hub => super::hub::card(ctrl, palette, inputs, selected_path.is_some()),
            LocalSection::Models => render_local_models_card(
                ctrl,
                palette,
                inputs,
                &models,
                selected_path.as_deref(),
                &cfg,
            ),
            LocalSection::Hardware => render_system_capabilities_card(ctrl, palette, inputs),
            LocalSection::Engines => render_local_engines_card(
                ctrl,
                palette,
                inputs,
                effective_engine,
                selected_label.as_deref(),
            ),
        }))
}

fn local_session(ctrl: &Arc<AppController>, p: &GestuPalette, chat_path: Option<&Path>) -> Div {
    let chat = ctrl.local_chat_selected();
    let voice = ctrl.local_voice_selected();
    let status = if voice {
        ctrl.voice_llama.status_snapshot()
    } else {
        ctrl.local_llama.status_snapshot()
    };
    let owner = if chat {
        "Chat"
    } else if voice {
        "Voice"
    } else {
        "Local models"
    };
    let text = if let Some(t) = ctrl.local_load_elapsed() {
        if chat || voice {
            format!("{owner} · Switching models · {t}s")
        } else {
            format!("Unloading · {t}s")
        }
    } else if !(chat || voice) {
        "Local models unloaded".into()
    } else if status.state == LocalEngineState::Ready {
        let name = status
            .active_model_path
            .as_deref()
            .and_then(Path::file_name)
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Connected".into());
        format!("{owner} · {name}")
    } else {
        format!("{owner} · Not loaded")
    };
    let off = ctrl.clone();
    let vc = ctrl.clone();
    let cc = ctrl.clone();
    let chat_path = chat_path.map(Path::to_path_buf);
    let voice_path = PathBuf::from(ctrl.settings.local_voice_model());
    let problem = ctrl.local_load_issue().or(status.last_error);
    settings_card_with(p, false, |card| {
        card.gap(px(9.))
        .child(card_header(IconName::Cpu,"Local models",Some(
            "Run one local model at a time. Switching unloads the other model. Local background jobs wait while local chat is paused."),p))
        .child(field_label(&text,p))
        .when_some(problem,|el,msg|el.child(div().text_size(px(12.)).text_color(argb_to_hsla(p.error)).child(msg)))
        .child(div().flex().flex_wrap().gap(px(6.))
            .when(!voice && voice_path.is_file(),|el|el.child(chip_pill("session-voice","Load voice",false,p,move |_,cx|{
                vc.select_voice_model(Some(voice_path.clone()));
                cx.refresh_windows();
            })))
            .when_some(chat_path.filter(|_|!chat),|el,path|el.child(chip_pill("session-chat","Load chat",false,p,move |_,cx|{
                cc.select_local_model(&path);
                cx.refresh_windows();
            })))
            .when(can_unload(status.state), |el| el.child(chip_pill("session-unload","Unload all",false,p,move |_,cx|{
                off.unload_all_local();
                cx.refresh_windows();
            }))))
    })
}

fn voice_model_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    models: &[gestu_llm::local_llama::LocalModelEntry],
) -> Div {
    let selected = ctrl.settings.local_voice_model();
    let enabled = ctrl.settings.voice_conversational_agent();
    let armed = ctrl.local_voice_selected();
    let status = ctrl.voice_llama.status_snapshot();
    let open = *read_recover(&inputs.voice_models_open);
    let toggle = inputs.voice_models_open.clone();
    let editing = *read_recover(&inputs.voice_persona_open);
    let edit = inputs.voice_persona_open.clone();
    let choose = ctrl.clone();
    let auto = ctrl.clone();
    let retry = ctrl.clone();
    let usable = models
        .iter()
        .filter_map(|m| m.file_path.as_ref())
        .filter(|p| crate::voice::local::voice_file(p))
        .collect::<Vec<_>>();
    let name = Path::new(&selected)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Automatic".into());
    let (label, tone) = match (enabled, selected.is_empty(), status.state) {
        (false, _, _) => ("Voice agent off".to_string(), BadgeTone::Neutral),
        (_, true, _) => ("Shared".into(), BadgeTone::Neutral),
        _ if !armed => ("Paused".into(), BadgeTone::Neutral),
        _ if ctrl.local_load_elapsed().is_some() => ("Loading…".into(), BadgeTone::Info),
        (_, _, LocalEngineState::Ready)
            if status.active_model_id.as_deref() == Some(selected.as_str()) =>
        {
            let device =
                if status.active_backend == Some(gestu_llm::local_llama::HardwareBackend::Gpu) {
                    "GPU"
                } else {
                    "CPU"
                };
            (
                format!(
                    "Ready · {device} · {}K",
                    status.context_window_tokens / 1024
                ),
                BadgeTone::Ok,
            )
        }
        (_, _, LocalEngineState::Error) => ("Unavailable".into(), BadgeTone::Error),
        (_, _, LocalEngineState::Uninitialized) => ("Not loaded".into(), BadgeTone::Neutral),
        _ => ("Loading…".into(), BadgeTone::Info),
    };
    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::LOCAL_VOICE),
        |card| {
            card.gap(px(12.0))
            .child(card_header(IconName::AudioLines, "Voice agent model", Some(
                if selected.is_empty() {
                    "Automatic uses an available local model or your chat provider. Choose a GGUF to keep voice conversations on this PC."
                } else {
                    "Local voice can use the GPU alongside cloud chat. Loading local chat pauses the dedicated voice model."
                }), palette))
            .child(div().flex().items_center().gap(px(8.0)).min_w_0()
                .child(div().flex_1().min_w_0().truncate().text_size(px(13.0))
                    .text_color(argb_to_hsla(palette.on_background)).font_weight(FontWeight::SEMIBOLD).child(name))
                .child(status_badge(label, None, tone, palette)))
            .child(div().flex().flex_wrap().gap(px(6.0))
                .child(action_pill_icon("choose-voice-model",
                    Some(if open { IconName::ChevronUp } else { IconName::ChevronDown }),
                    if selected.is_empty() { "Choose local model" } else { "Change model" },
                    true, false, palette, move |_, cx| {
                        *write_recover(&toggle) = !open;
                        cx.refresh_windows();
                    })
                    .role(gpui_kit::Role::Button)
                    .aria_label("Choose local voice model")
                    .aria_expanded(open)
                    .when_some(inputs.is_highlighted(card_ids::LOCAL_VOICE).control_focus(),
                        |button, focus| button.track_focus(&focus)))
                .child(chip_pill("voice-edit-persona", if editing { "Hide persona" } else { "Edit persona" },
                    editing, palette, move |_, cx| {
                        *write_recover(&edit) = !editing;
                        cx.refresh_windows();
                    }))
                .when(!selected.is_empty(), |row| row.child(chip_pill(
                    "voice-auto", "Use automatic", false, palette, move |_, cx| {
                        auto.select_voice_model(None);
                        cx.refresh_windows();
                    })))
                .when(!selected.is_empty() && (!armed || matches!(status.state, LocalEngineState::Error | LocalEngineState::Uninitialized)), |row| {
                    let path = PathBuf::from(&selected);
                    row.child(chip_pill("retry-voice", if enabled { "Load" } else { "Enable" }, false, palette, move |_, cx| {
                        retry.select_voice_model(Some(path.clone()));
                        cx.refresh_windows();
                    }))
                }))
            .when(editing, |card| card.child(super::sections_core::voice_persona_editor(ctrl, palette, inputs)))
            .when(open, |card| {
                let close = inputs.voice_models_open.clone();
                card.child(div().flex().flex_col().gap(px(8.0)).min_w_0()
                    .children(usable.into_iter().map(|p| {
                        let file = p.clone();
                        let select = ctrl.clone();
                        let close = inputs.voice_models_open.clone();
                        let current = p == Path::new(&selected);
                        div().flex().items_center().min_w_0().gap(px(8.0))
                            .child(div().flex_1().min_w_0().truncate().text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(p.file_name().unwrap_or_default().to_string_lossy().into_owned()))
                            .child(chip_pill(format!("voice-file-{}", p.display()),
                                if current && armed { "Selected" } else { "Use for voice" }, current && armed, palette, move |_, cx| {
                                    *write_recover(&close) = false;
                                    select.select_voice_model(Some(file.clone()));
                                    cx.refresh_windows();
                                }))
                    }))
                    .child(div().flex().child(action_pill_icon("browse-voice-gguf", Some(IconName::HardDrive),
                        "Browse for GGUF…", false, false, palette, move |_, cx| {
                            let c = choose.clone();
                            let close = close.clone();
                            crate::dialogs::run(cx, || rfd::FileDialog::new()
                                .set_title("Choose the voice agent's language model")
                                .add_filter("GGUF language model", &["gguf"]).pick_file(),
                                move |path, _| {
                                    *write_recover(&close) = false;
                                    c.select_voice_model(Some(path));
                                });
                        }))))
            })
        },
    )
}

fn render_system_capabilities_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let state = HardwareReportPreview::ensure_or_refresh(ctrl, &inputs.hardware_report, false);
    let line = hairline(palette);
    let c_refresh = ctrl.clone();
    let slot_refresh = inputs.hardware_report.clone();

    let (badge_label, badge_tone) = match state.as_ref().and_then(|(r, _, _)| r.as_ref()) {
        Some(Ok(adv)) => {
            let tone = match adv.tier {
                HardwareTier::EnterpriseCpuOnly => BadgeTone::Warn,
                HardwareTier::EntryGpu => BadgeTone::Info,
                HardwareTier::MidrangeGpu | HardwareTier::WorkstationGpu => BadgeTone::Ok,
            };
            (adv.tier_title.clone(), tone)
        }
        Some(Err(_)) => ("Probe unavailable".to_string(), BadgeTone::Warn),
        None => ("Checking…".to_string(), BadgeTone::Neutral),
    };

    settings_card_with(palette, false, |card| {
        let mut inner = card.child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_1().min_w(px(180.)).child(card_header(
                    IconName::Cpu,
                    "This System",
                    Some("Hardware for local AI"),
                    palette,
                )))
                .child(status_badge(badge_label, None, badge_tone, palette))
                .child(action_pill_icon(
                    "system-cap-refresh",
                    Some(IconName::RefreshCw),
                    "Refresh",
                    false,
                    false,
                    palette,
                    move |_, cx| {
                        let _ = HardwareReportPreview::ensure_or_refresh(
                            &c_refresh,
                            &slot_refresh,
                            true,
                        );
                        cx.refresh_windows();
                    },
                )),
        );

        match state {
            Some((Some(Ok(adv)), checked_time, _)) => {
                let mem_line = match checked_time {
                    Some(t) => format!("{} · checked {t}", adv.memory_line),
                    None => adv.memory_line.clone(),
                };
                inner = inner
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(GestuRadius::CHIP))
                            .border_1()
                            .border_color(line)
                            .bg(argb_to_hsla(palette.surface_container))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(mem_line),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(adv.summary.clone()),
                            ),
                    )
                    .child(field_label("Best-Fit Models For This System:", palette))
                    .child(div().flex().flex_col().gap(px(4.0)).children(
                        adv.recommended_models.into_iter().map(|item| {
                            div()
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!("• {item}"))
                        }),
                    ))
                    .child(field_label("Runtime & Auto-Sizing Profile:", palette))
                    .child(div().flex().flex_col().gap(px(4.0)).children(
                        adv.capabilities.into_iter().map(|item| {
                            div()
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!("• {item}"))
                        }),
                    ));
            }
            Some((Some(Err(err)), _, _)) => {
                inner = inner.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(format!("Hardware probe unavailable: {err}")),
                );
            }
            _ => {
                inner = inner.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Detecting system RAM and GPU VRAM…"),
                );
            }
        }
        inner
    })
}

fn render_local_models_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    models: &[gestu_llm::local_llama::LocalModelEntry],
    selected_path: Option<&Path>,
    cfg: &LocalEngineLaunchConfig,
) -> Div {
    let folders = ctrl.model_folders();
    let line = hairline(palette);

    let gguf_count = models
        .iter()
        .filter(|m| LocalModelFormat::from_str_lossy(&m.format) == LocalModelFormat::Gguf)
        .count();
    let basalt_count = models
        .iter()
        .filter(|m| LocalModelFormat::from_str_lossy(&m.format) == LocalModelFormat::Basalt)
        .count();
    let hf_count = models
        .iter()
        .filter(|m| LocalModelFormat::from_str_lossy(&m.format) == LocalModelFormat::SafeTensors)
        .count();

    let c_folder = ctrl.clone();
    let c_import = ctrl.clone();
    let c_memory = ctrl.clone();
    let memory = inputs.model_fit.clone();
    let snapshot = read_recover(&memory)
        .as_ref()
        .filter(|preview| preview.path.is_none())
        .map(ModelFitPreview::text);

    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::SERVICES_LOCAL_MODELS),
        |card| {
            let models_open = *read_recover(&inputs.local_models_open);
            let models_toggle = inputs.local_models_open.clone();
            let card = card.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div().flex_1().child(card_header(
                            IconName::HardDrive,
                            &format!("Local Models ({})", models.len()),
                            Some("Select a model file to run on this PC. Only engine options that apply to the chosen model appear below."),
                            palette,
                        )),
                    )
                    .child(action_pill_icon(
                        "local-models-toggle",
                        Some(if models_open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        }),
                        "",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            let mut s = write_recover(&models_toggle);
                            *s = !*s;
                            drop(s);
                            cx.refresh_windows();
                        },
                    ).role(gpui_kit::Role::Button)
                        .aria_label("Local chat models")
                        .aria_expanded(models_open)
                        .when_some(inputs.is_highlighted(card_ids::SERVICES_LOCAL_MODELS).control_focus(),
                            |button, focus| button.track_focus(&focus))),
            );
            if !models_open {
                return card;
            }
            card
                // Format counts & actions bar
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(6.0))
                                .child(status_badge(
                                    format!("GGUF: {gguf_count}"),
                                    None,
                                    BadgeTone::Primary,
                                    palette,
                                ))
                                .child(status_badge(
                                    format!("BASALT: {basalt_count}"),
                                    None,
                                    BadgeTone::Secondary,
                                    palette,
                                ))
                                .child(status_badge(
                                    format!("HF SafeTensors: {hf_count}"),
                                    None,
                                    BadgeTone::Info,
                                    palette,
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(6.0))
                                .child(chip_pill(
                                    "local-memory",
                                    "Check hardware",
                                    false,
                                    palette,
                                    move |_, cx| {
                                        ModelFitPreview::request(&c_memory, &memory, None);
                                        cx.refresh_windows();
                                    },
                                ))
                                .child(action_pill_icon(
                                    "add-model-folder-btn",
                                    Some(IconName::FolderPlus),
                                    "Add Model Folder...",
                                    true,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        let c_folder = c_folder.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || {
                                                rfd::FileDialog::new()
                                                    .set_title("Choose a folder with GGUF, Basalt, or SafeTensors models")
                                                    .pick_folder()
                                            },
                                            move |dir, _| {
                                                c_folder.add_model_folder(&dir);
                                            },
                                        );
                                        cx.refresh_windows();
                                    },
                                ))
                                .child(action_pill_icon(
                                    "import-gguf-btn",
                                    Some(IconName::Upload),
                                    "Import GGUF",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        let c_import = c_import.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || {
                                                rfd::FileDialog::new()
                                                    .add_filter("GGUF Models", &["gguf"])
                                                    .pick_file()
                                            },
                                            move |path, _| {
                                                let fname = path
                                                    .file_name()
                                                    .and_then(|s| s.to_str())
                                                    .unwrap_or("model.gguf")
                                                    .to_string();
                                                let _ = c_import.ui_tx.send(
                                                    UiNotification::StatusMessage(format!(
                                                        "Copying {fname} in background (window stays responsive)..."
                                                    )),
                                                );
                                                let c_bg = c_import.clone();
                                                c_import.runtime.spawn_blocking(move || {
                                                    let msg = match c_bg.import_local_gguf(&path) {
                                                        Ok(entry) => format!(
                                                            "Imported local model '{}'",
                                                            entry.display_name
                                                        ),
                                                        Err(e) => format!("GGUF import failed: {e}"),
                                                    };
                                                    let _ = c_bg
                                                        .ui_tx
                                                        .send(UiNotification::StatusMessage(msg));
                                                    let _ = c_bg.ui_tx.send(UiNotification::Refresh);
                                                });
                                            },
                                        );
                                    },
                                )),
                        ),
                )
                .when_some(snapshot, |el, text| {
                    el.child(
                        div()
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_background))
                            .child(text),
                    )
                })
                // Scanned folders chips
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .child(field_label("Scanned folders (in-place):", palette))
                        .child(status_badge(
                            r"%LOCALAPPDATA%\Gestu Data\models",
                            Some(IconName::Folder),
                            BadgeTone::Neutral,
                            palette,
                        ))
                        .children(folders.into_iter().map(|f| {
                            let c_rm = ctrl.clone();
                            let f_rm = f.clone();
                            chip_pill(
                                format!("model-folder-{f}"),
                                format!("{f}  ×"),
                                true,
                                palette,
                                move |_, cx| {
                                    c_rm.remove_model_folder(&f_rm);
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .when(models.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("No local models found yet. Add a folder such as E:\\Models — GGUF, Basalt (.basalt), and HF SafeTensors folders run directly in place."),
                    )
                })
                .children(models.iter().cloned().map(|m| {
                    let fmt = LocalModelFormat::from_str_lossy(&m.format);
                    let fmt_tone = match fmt {
                        LocalModelFormat::Gguf => BadgeTone::Primary,
                        LocalModelFormat::Basalt => BadgeTone::Secondary,
                        LocalModelFormat::SafeTensors => BadgeTone::Info,
                    };
                    let is_sel = ctrl.local_chat_selected() && match (selected_path, &m.file_path) {
                        (Some(sel), Some(p)) => {
                            sel == p.as_path()
                                || std::fs::canonicalize(sel).ok()
                                    == std::fs::canonicalize(p).ok()
                        }
                        _ => !cfg.selected_local_model_id.is_empty()
                            && cfg.selected_local_model_id == m.id,
                    };
                    let sibling_basalt = if fmt == LocalModelFormat::SafeTensors {
                        m.file_path.as_deref().and_then(find_sibling_basalt_pack)
                    } else {
                        None
                    };

                    let path_sel = m.file_path.clone();
                    let c_fit = ctrl.clone();
                    let fit = inputs.model_fit.clone();
                    let fit_result = read_recover(&fit)
                        .as_ref()
                        .filter(|preview| preview.path.is_some() && preview.path == m.file_path)
                        .map(ModelFitPreview::text);
                    let is_imported = m.is_imported;
                    let mid_sel = m.id.clone();
                    let mid_del = m.id.clone();
                    let c_sel = ctrl.clone();
                    let c_del = ctrl.clone();

                    let quant_label = m.quantization.clone();
                    let arch_suffix = m
                        .architecture
                        .as_deref()
                        .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("basalt"))
                        .map(|a| format!(" · {a}"))
                        .unwrap_or_default();

                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(10.0))
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .border_color(if is_sel {
                            argb_alpha(palette.secondary, 0.55)
                        } else {
                            line
                        })
                        .bg(if is_sel {
                            argb_alpha(palette.secondary_container, 0.65)
                        } else {
                            argb_to_hsla(palette.surface_container)
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(status_badge(fmt.badge(), None, fmt_tone, palette))
                                        .when_some(quant_label, |el, q| {
                                            el.child(status_badge(q, None, BadgeTone::Neutral, palette))
                                        })
                                        .when(m.supports_vision, |el| {
                                            el.child(status_badge(
                                                "Vision",
                                                Some(IconName::Eye),
                                                BadgeTone::Ok,
                                                palette,
                                            ))
                                        })
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(m.display_name),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.0))
                                        .font_family("JetBrains Mono")
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(format!(
                                            "{} · {}{arch_suffix}",
                                            m.file_name,
                                            format_bytes(m.size_bytes)
                                        )),
                                )
                                .when_some(fit_result, |el, text| {
                                    el.child(
                                        div()
                                            .w_full()
                                            .text_size(px(12.0))
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(text),
                                    )
                                })
                                .when_some(sibling_basalt, |el, basalt_path| {
                                    let bname = basalt_path
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("sibling .basalt");
                                    el.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(argb_to_hsla(palette.secondary))
                                            .child(format!("Uses Basalt pack {bname}")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .flex_shrink_0()
                                .when_some(m.file_path.clone(), |row, path| {
                                    row.child(chip_pill(
                                        format!("local-fit-{}", path.display()),
                                        "Check fit",
                                        false,
                                        palette,
                                        move |_, cx| {
                                            ModelFitPreview::request(&c_fit, &fit, Some(path.clone()));
                                            cx.refresh_windows();
                                        },
                                    ))
                                })
                                .child(inputs.is_highlighted(&format!("local-sel-{}", m.id)).control(chip_pill(
                                    format!("local-sel-{}", m.id),
                                    if is_sel { "Chat" } else { "Use for chat" },
                                    is_sel,
                                    palette,
                                    move |_, cx| {
                                        match &path_sel {
                                            Some(p) => c_sel.select_local_model(p),
                                            None => c_sel.update_local_engine_config(|next| {
                                                next.selected_local_model_id = mid_sel.clone();
                                            }),
                                        }
                                        cx.refresh_windows();
                                    },
                                ), None))
                                .when(is_imported, |row| {
                                    row.child(action_pill_icon(
                                        format!("local-del-{}", m.id),
                                        Some(IconName::Trash),
                                        "Delete",
                                        false,
                                        true,
                                        palette,
                                        move |_, cx| {
                                            let msg = match c_del.delete_local_gguf(&mid_del) {
                                                Ok(()) => format!("Deleted local model '{mid_del}'"),
                                                Err(e) => format!("Delete failed: {e}"),
                                            };
                                            let _ = c_del
                                                .ui_tx
                                                .send(UiNotification::StatusMessage(msg));
                                            cx.refresh_windows();
                                        },
                                    ))
                                }),
                        )
                }))
        },
    )
}

fn render_engine_status_strip(
    ctrl: &Arc<AppController>,
    status: LocalEngineStatusSnapshot,
    palette: &GestuPalette,
) -> Div {
    let line = hairline(palette);
    let state_label = match status.state {
        LocalEngineState::Uninitialized => "Stopped",
        LocalEngineState::Initializing => "Starting",
        LocalEngineState::Ready => "Ready",
        LocalEngineState::Error => "Error",
    };
    let state_tone = match status.state {
        LocalEngineState::Ready => BadgeTone::Ok,
        LocalEngineState::Initializing => BadgeTone::Info,
        LocalEngineState::Error => BadgeTone::Error,
        LocalEngineState::Uninitialized => BadgeTone::Neutral,
    };
    let timing_suffix = status
        .last_timings
        .as_ref()
        .map(|t| format!(" · {:.1} tok/s", t.tokens_per_second))
        .unwrap_or_default();
    let backend_badge = status.active_backend.and_then(|b| match b {
        gestu_llm::local_llama::HardwareBackend::Gpu => Some(("GPU", BadgeTone::Ok)),
        gestu_llm::local_llama::HardwareBackend::Cpu => Some(("CPU", BadgeTone::Info)),
        gestu_llm::local_llama::HardwareBackend::Auto => None,
    });
    let is_loaded = matches!(
        status.state,
        LocalEngineState::Ready | LocalEngineState::Initializing
    );
    let c_unload = ctrl.clone();

    div()
        .w_full()
        .p(px(12.0))
        .rounded(px(GestuRadius::CHIP))
        .border_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(status_badge(state_label, None, state_tone, palette))
                        .when_some(backend_badge, |row, (lbl, tone)| {
                            row.child(status_badge(lbl, None, tone, palette))
                        })
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!(
                                    "Active: {} · Context: {} tok{timing_suffix}",
                                    status.active_model_id.as_deref().unwrap_or("None"),
                                    status.context_window_tokens
                                )),
                        ),
                )
                .when(is_loaded, |row| {
                    row.child(action_pill_icon(
                        "local-engine-unload-btn",
                        Some(IconName::Square),
                        "Unload",
                        false,
                        true,
                        palette,
                        move |_, cx| {
                            c_unload.unload_local_llama();
                            let _ = c_unload
                                .ui_tx
                                .send(UiNotification::StatusMessage("Unloaded local model".into()));
                            cx.refresh_windows();
                        },
                    ))
                }),
        )
        .when_some(status.memory_status, |el, message| {
            el.child(
                div()
                    .text_size(px(12.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(message),
            )
        })
        .when_some(status.active_server_url, |el, url| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .font_family("JetBrains Mono")
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(format!("Endpoint: {url}")),
            )
        })
        .when_some(status.last_error, |el, err| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .text_color(argb_to_hsla(palette.error))
                    .child(format!("Last error: {err}")),
            )
        })
}

fn render_local_engines_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    engine: SelectedLocalEngine,
    selected_model_name: Option<&str>,
) -> Div {
    let model_label = selected_model_name.unwrap_or("selected model");
    let (title, subtitle) = match engine {
        SelectedLocalEngine::None => (
            "Model Engine Settings".to_string(),
            "Select a local model above to configure its supporting engine.".to_string(),
        ),
        SelectedLocalEngine::Gguf => (
            "GGUF Engine (llama-server)".to_string(),
            format!("Options for {model_label}"),
        ),
        SelectedLocalEngine::Basalt => (
            "Basalt / Adamant Engine".to_string(),
            format!("Options for {model_label}"),
        ),
        SelectedLocalEngine::SafeTensors => (
            "SafeTensors Runtime".to_string(),
            format!("Options for {model_label}"),
        ),
    };

    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::SERVICES_LOCAL_ENGINES),
        |card| {
            if engine == SelectedLocalEngine::None {
                let status = ctrl.local_llama.status_snapshot();
                let show_status = status.state != LocalEngineState::Uninitialized;
                return card
                    .child(card_header(IconName::Cpu, &title, Some(&subtitle), palette))
                    .when(show_status, |el| {
                        el.child(render_engine_status_strip(ctrl, status, palette))
                    });
            }

            let engines_open = *read_recover(&inputs.local_engines_open);
            let engines_toggle = inputs.local_engines_open.clone();
            let c_rescan = ctrl.clone();
            let probe_rescan = inputs.local_engine_probe.clone();

            let card = card.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap(px(10.0))
                    .child(div().flex_1().min_w_0().child(card_header(
                        IconName::Cpu,
                        &title,
                        Some(&subtitle),
                        palette,
                    )))
                    .child(action_pill_icon(
                        "local-engines-rescan",
                        Some(IconName::RefreshCw),
                        "Re-scan",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            let fresh = LocalEngineProbeSnapshot::probe(&c_rescan);
                            *write_recover(&probe_rescan) = Some(fresh);
                            cx.refresh_windows();
                        },
                    ))
                    .child(action_pill_icon(
                        "local-engines-toggle",
                        Some(if engines_open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        }),
                        "",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            let mut s = write_recover(&engines_toggle);
                            *s = !*s;
                            drop(s);
                            cx.refresh_windows();
                        },
                    )),
            );
            if !engines_open {
                return card;
            }

            let probe = get_or_refresh_probe(ctrl, inputs);
            match engine {
                SelectedLocalEngine::None => card,
                SelectedLocalEngine::Gguf => {
                    render_gguf_engine_body(card, ctrl, palette, inputs, &probe)
                }
                SelectedLocalEngine::Basalt => {
                    render_basalt_engine_body(card, ctrl, palette, inputs, &probe)
                }
                SelectedLocalEngine::SafeTensors => {
                    render_safetensors_engine_body(card, ctrl, palette, inputs, &probe)
                }
            }
        },
    )
}

fn render_gguf_engine_body(
    card: Div,
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    probe: &LocalEngineProbeSnapshot,
) -> Div {
    let status = ctrl.local_llama.status_snapshot();
    let cfg = ctrl.settings.local_engine_launch_config();
    let line = hairline(palette);
    let advanced_open = *read_recover(&inputs.local_advanced_open);
    let adv_toggle = inputs.local_advanced_open.clone();

    let ctx_presets = gestu_llm::local_llama::CONTEXT_PRESETS;
    let gpu_presets: &[(i32, &str)] = &[
        (99, "Prefer GPU (99)"),
        (24, "Balanced (24)"),
        (0, "CPU Only"),
    ];
    let kv_presets: &[(&str, &str)] = &[
        (LocalEngineLaunchConfig::KV_QUANT_F16, "f16 (Uncompressed)"),
        (LocalEngineLaunchConfig::KV_QUANT_Q8_0, "q8_0 (Balanced)"),
        (LocalEngineLaunchConfig::KV_QUANT_Q4_0, "q4_0 (Low VRAM)"),
    ];
    let headroom_presets: &[(i32, &str)] = &[(1536, "1.5 GiB"), (2048, "2 GiB"), (4096, "4 GiB")];
    let ram_cache_presets: &[(i32, &str)] =
        &[(0, "Off"), (4096, "4 GB"), (8192, "8 GB"), (12288, "12 GB")];
    let moe_presets: &[(i32, &str)] = &[
        (0, "Auto"),
        (-1, "All Experts in RAM (-cmoe)"),
        (8, "First 8 in RAM"),
        (16, "First 16 in RAM"),
        (24, "First 24 in RAM"),
    ];
    let thread_presets: &[(i32, &str)] = &[(0, "Auto"), (4, "4"), (8, "8"), (12, "12"), (16, "16")];
    let idle_presets: &[(i32, &str)] = &[
        (0, "Never"),
        (5, "5 min"),
        (15, "15 min"),
        (30, "30 min"),
        (60, "60 min"),
    ];

    let c_apply_llama = ctrl.clone();
    let exe_in = inputs.local_server_exe.clone();
    let url_in = inputs.local_external_url.clone();
    let ext_key_in = inputs.local_external_api_key.clone();
    let probe_apply_llama = inputs.local_engine_probe.clone();
    let install_status = read_recover(&inputs.runtime_install_status).clone();
    let is_installing = inputs
        .runtime_installing
        .load(std::sync::atomic::Ordering::Acquire);
    let lan_port: u16 = status
        .active_server_url
        .as_deref()
        .and_then(|u| u.rsplit_once(':'))
        .and_then(|(_, p)| p.trim_end_matches('/').parse().ok())
        .unwrap_or(gestu_llm::local_llama::DEFAULT_SERVER_PORT);
    let lan_url = format!(
        "http://{}:{lan_port}",
        probe.lan_ip.as_deref().unwrap_or("<this-PC-IP>")
    );
    let lan_key_display = cfg.lan_api_key.clone();
    let c_lan_toggle = ctrl.clone();
    let c_lan_regen = ctrl.clone();
    let lan_url_copy = lan_url.clone();
    let lan_key_copy = lan_key_display.clone();
    let c_copy_url_note = ctrl.clone();
    let c_copy_key_note = ctrl.clone();
    let runtime_backends = [
        (LlamaRuntimeBackend::Cuda124, "CUDA 12.4"),
        (LlamaRuntimeBackend::Vulkan, "Vulkan"),
        (LlamaRuntimeBackend::Cpu, "CPU AVX2"),
    ];

    card.child(render_engine_status_strip(ctrl, status, palette))
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(GestuRadius::CHIP))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(engine_status_row(
                    &match (
                        probe
                            .llama_exe
                            .as_deref()
                            .is_some_and(gestu_llm::local_llama::is_bundled_cpu_runner),
                        probe.llama_build,
                    ) {
                        (true, Some(b)) => format!("Bundled GGUF engine · CPU only · b{b}"),
                        (true, None) => "Bundled GGUF engine · CPU only".to_string(),
                        (false, Some(b)) => format!("llama-server.exe (GGUF · b{b})"),
                        (false, None) => "llama-server.exe (GGUF)".to_string(),
                    },
                    probe
                        .llama_exe
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .as_deref(),
                    "Not found on PATH or default folders — use the 1-click installer below or set a custom path.",
                    palette,
                ))
                .child(field_label("1-Click Runtime Installer (official llama.cpp):", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(runtime_backends.iter().copied().map(|(backend, short)| {
                            let c_inst = ctrl.clone();
                            let status_slot = inputs.runtime_install_status.clone();
                            let busy_flag = inputs.runtime_installing.clone();
                            let probe_slot = inputs.local_engine_probe.clone();
                            let recommended = probe.recommended_backend == backend;
                            let lbl = if is_installing {
                                format!("Installing… ({short})")
                            } else if recommended {
                                format!("Install {short} (Recommended)")
                            } else {
                                format!("Install {short}")
                            };
                            action_pill_icon(
                                format!("gguf-install-{short}"),
                                Some(IconName::Download),
                                lbl,
                                recommended && !is_installing,
                                is_installing,
                                palette,
                                move |_, cx| {
                                    if busy_flag.swap(true, std::sync::atomic::Ordering::AcqRel) {
                                        return;
                                    }
                                    *write_recover(&status_slot) = Some(format!(
                                        "Downloading latest official llama.cpp ({})…",
                                        backend.label()
                                    ));
                                    cx.refresh_windows();
                                    let c_bg = c_inst.clone();
                                    let status_bg = status_slot.clone();
                                    let busy_bg = busy_flag.clone();
                                    let probe_bg = probe_slot.clone();
                                    c_inst.runtime.spawn(async move {
                                        // Stop any managed llama-server before overwriting binaries on Windows.
                                        c_bg.local_llama.shutdown().await;
                                        c_bg.voice_llama.shutdown().await;
                                        let target_dir = c_bg.data_dir.join("llama");
                                        let client = reqwest::Client::new();
                                        let res = install_latest_llama_server(
                                            &client,
                                            backend,
                                            &target_dir,
                                        )
                                        .await;
                                        match res {
                                            Ok(installed) => {
                                                let mut next =
                                                    c_bg.settings.local_engine_launch_config();
                                                next.server_exe_path =
                                                    installed.exe_path.display().to_string();
                                                c_bg.settings.set_local_engine_launch_config(&next);
                                                c_bg.reload_local_llama_config();
                                                *write_recover(&probe_bg) =
                                                    Some(LocalEngineProbeSnapshot::probe(&c_bg));
                                                *write_recover(&status_bg) = Some(format!(
                                                    "Installed llama.cpp {} ({}, {} files) at {}",
                                                    installed.tag,
                                                    installed.backend.label(),
                                                    installed.files_extracted,
                                                    installed.exe_path.display()
                                                ));
                                            }
                                            Err(err) => {
                                                *write_recover(&status_bg) =
                                                    Some(format!("Install failed: {err}"));
                                            }
                                        }
                                        busy_bg.store(false, std::sync::atomic::Ordering::Release);
                                        let _ = c_bg.ui_tx.send(UiNotification::Refresh);
                                    });
                                },
                            )
                        })),
                )
                .when_some(install_status, |el, msg| {
                    el.child(
                        div()
                            .text_size(px(11.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(msg),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .p(px(10.0))
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container_low))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(toggle_row(
                            "gguf-lan-hub-toggle",
                            Some(IconName::Server),
                            "Office LAN Hub (share this PC's model)",
                            "Binds llama-server to 0.0.0.0 with Bearer auth so thin office laptops can connect over LAN.",
                            cfg.share_on_lan,
                            palette,
                            move |_, cx| {
                                let mut next = c_lan_toggle.settings.local_engine_launch_config();
                                next.share_on_lan = !next.share_on_lan;
                                if next.share_on_lan && next.lan_api_key.trim().is_empty() {
                                    next.lan_api_key = generate_lan_api_key();
                                }
                                c_lan_toggle.settings.set_local_engine_launch_config(&next);
                                c_lan_toggle.reload_local_llama_config();
                                cx.refresh_windows();
                            },
                        ))
                        .when(cfg.share_on_lan, move |lan| {
                            lan.child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(format!("LAN Endpoint: {lan_url}")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child(
                                        "On thin laptops: Settings → Local AI → Advanced → paste LAN Endpoint & Bearer Key. Windows Firewall may prompt once for local subnet access.",
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .child(action_pill_icon(
                                        "gguf-copy-lan-url",
                                        Some(IconName::Copy),
                                        "Copy LAN URL",
                                        false,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            cx.write_to_clipboard(
                                                gpui_kit::ClipboardItem::new_string(
                                                    lan_url_copy.clone(),
                                                ),
                                            );
                                            let _ = c_copy_url_note.ui_tx.send(
                                                UiNotification::StatusMessage(
                                                    "Copied LAN Hub URL".into(),
                                                ),
                                            );
                                        },
                                    ))
                                    .child(action_pill_icon(
                                        "gguf-copy-lan-key",
                                        Some(IconName::Key),
                                        "Copy Bearer Key",
                                        false,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            cx.write_to_clipboard(
                                                gpui_kit::ClipboardItem::new_string(
                                                    lan_key_copy.clone(),
                                                ),
                                            );
                                            let _ = c_copy_key_note.ui_tx.send(
                                                UiNotification::StatusMessage(
                                                    "Copied LAN Hub Bearer key".into(),
                                                ),
                                            );
                                        },
                                    ))
                                    .child(action_pill_icon(
                                        "gguf-regen-lan-key",
                                        Some(IconName::RefreshCw),
                                        "Regenerate Key",
                                        false,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            let mut next = c_lan_regen
                                                .settings
                                                .local_engine_launch_config();
                                            next.lan_api_key = generate_lan_api_key();
                                            c_lan_regen
                                                .settings
                                                .set_local_engine_launch_config(&next);
                                            c_lan_regen.reload_local_llama_config();
                                            cx.refresh_windows();
                                        },
                                    )),
                            )
                        }),
                )
                .child(field_label("Context Window Size:", palette))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Auto scales context to your PC's RAM/VRAM automatically; manual presets are always honored."),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(ctx_presets.iter().copied().map(|(ctx, lbl)| {
                            let c_ctx = ctrl.clone();
                            chip_pill(
                                format!("gguf-ctx-{ctx}"),
                                lbl,
                                cfg.ctx_size == ctx,
                                palette,
                                move |_, cx| {
                                    let mut next = c_ctx.settings.local_engine_launch_config();
                                    next.ctx_size = ctx;
                                    c_ctx.settings.set_local_engine_launch_config(&next);
                                    c_ctx.reload_local_llama_config();
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(field_label("GPU Offload:", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(gpu_presets.iter().copied().map(|(layers, lbl)| {
                            let c_gpu = ctrl.clone();
                            let active = if layers == 99 {
                                cfg.gpu_layers >= 99 || cfg.gpu_layers < 0
                            } else {
                                cfg.gpu_layers == layers
                            };
                            chip_pill(
                                format!("gguf-gpu-{layers}"),
                                lbl,
                                active,
                                palette,
                                move |_, cx| {
                                    let mut next = c_gpu.settings.local_engine_launch_config();
                                    next.gpu_layers = layers;
                                    c_gpu.settings.set_local_engine_launch_config(&next);
                                    c_gpu.reload_local_llama_config();
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(field_label("Idle Auto-Unload:", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(idle_presets.iter().copied().map(|(mins, lbl)| {
                            let c_id = ctrl.clone();
                            chip_pill(
                                format!("gguf-idle-{mins}"),
                                lbl,
                                cfg.idle_unload_minutes == mins,
                                palette,
                                move |_, cx| {
                                    let mut next = c_id.settings.local_engine_launch_config();
                                    next.idle_unload_minutes = mins;
                                    c_id.settings.set_local_engine_launch_config(&next);
                                    c_id.reload_local_llama_config();
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(
                    div()
                        .pt(px(4.0))
                        .border_t_1()
                        .border_color(line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(field_label("Advanced GGUF tuning & custom runner", palette))
                        .child(action_pill_icon(
                            "gguf-advanced-toggle",
                            Some(if advanced_open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            }),
                            if advanced_open { "Hide" } else { "Show" },
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                let mut s = write_recover(&adv_toggle);
                                *s = !*s;
                                drop(s);
                                cx.refresh_windows();
                            },
                        )),
                )
                .when(advanced_open, |el| {
                    el.child({
                        let c_fa = ctrl.clone();
                        let fa = cfg.flash_attn;
                        toggle_row(
                            "gguf-flash-attn",
                            Some(IconName::Zap),
                            "Flash Attention",
                            "Reduces KV-cache memory usage and speeds up long context prefill.",
                            fa,
                            palette,
                            move |_, cx| {
                                let mut next = c_fa.settings.local_engine_launch_config();
                                next.flash_attn = !fa;
                                c_fa.settings.set_local_engine_launch_config(&next);
                                c_fa.reload_local_llama_config();
                                cx.refresh_windows();
                            },
                        )
                    })
                    .child(field_label("KV Cache Quantization:", palette))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(kv_presets.iter().copied().map(|(val, lbl)| {
                                let c_kv = ctrl.clone();
                                chip_pill(
                                    format!("gguf-kv-{val}"),
                                    lbl,
                                    cfg.kv_cache_quant.eq_ignore_ascii_case(val),
                                    palette,
                                    move |_, cx| {
                                        let mut next = c_kv.settings.local_engine_launch_config();
                                        next.kv_cache_quant = val.to_string();
                                        c_kv.settings.set_local_engine_launch_config(&next);
                                        c_kv.reload_local_llama_config();
                                        cx.refresh_windows();
                                    },
                                )
                            })),
                    )
                    .child({
                        let c_nkvo = ctrl.clone();
                        let kv_in_ram = cfg.kv_cache_in_ram;
                        toggle_row(
                            "gguf-kv-in-ram",
                            Some(IconName::Cpu),
                            "Keep KV Cache in RAM (-nkvo)",
                            "Keeps model weights on GPU while placing large KV caches in system RAM.",
                            kv_in_ram,
                            palette,
                            move |_, cx| {
                                let mut next = c_nkvo.settings.local_engine_launch_config();
                                next.kv_cache_in_ram = !kv_in_ram;
                                c_nkvo.settings.set_local_engine_launch_config(&next);
                                c_nkvo.reload_local_llama_config();
                                cx.refresh_windows();
                            },
                        )
                    })
                    .child(field_label("Hybrid MoE Expert Offload (VRAM + RAM/NVMe):", palette))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("Auto detects sparse MoE GGUF models and splits cold experts to RAM when VRAM fills; manual choices are always honored."),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(moe_presets.iter().copied().map(|(layers, lbl)| {
                                let c_moe = ctrl.clone();
                                chip_pill(
                                    format!("gguf-moe-{layers}"),
                                    lbl,
                                    cfg.moe_cpu_layers == layers,
                                    palette,
                                    move |_, cx| {
                                        let mut next = c_moe.settings.local_engine_launch_config();
                                        next.moe_cpu_layers = layers;
                                        c_moe.settings.set_local_engine_launch_config(&next);
                                        c_moe.reload_local_llama_config();
                                        cx.refresh_windows();
                                    },
                                )
                            })),
                    )
                    .child(field_label("CPU Decode Threads:", palette))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(thread_presets.iter().copied().map(|(threads, lbl)| {
                                let c_th = ctrl.clone();
                                chip_pill(
                                    format!("gguf-threads-{threads}"),
                                    lbl,
                                    cfg.threads == threads,
                                    palette,
                                    move |_, cx| {
                                        let mut next = c_th.settings.local_engine_launch_config();
                                        next.threads = threads;
                                        c_th.settings.set_local_engine_launch_config(&next);
                                        c_th.reload_local_llama_config();
                                        cx.refresh_windows();
                                    },
                                )
                            })),
                    )
                    .child(field_label("VRAM Headroom (-fitt):", palette))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(headroom_presets.iter().copied().map(|(mb, lbl)| {
                                let c_hr = ctrl.clone();
                                chip_pill(
                                    format!("gguf-headroom-{mb}"),
                                    lbl,
                                    cfg.vram_headroom_mb.max(1536) == mb,
                                    palette,
                                    move |_, cx| {
                                        let mut next = c_hr.settings.local_engine_launch_config();
                                        next.vram_headroom_mb = mb;
                                        c_hr.settings.set_local_engine_launch_config(&next);
                                        c_hr.reload_local_llama_config();
                                        cx.refresh_windows();
                                    },
                                )
                            })),
                    )
                    .child(field_label("RAM Prompt Cache:", palette))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(ram_cache_presets.iter().copied().map(|(mb, lbl)| {
                                let c_rc = ctrl.clone();
                                chip_pill(
                                    format!("gguf-ram-cache-{mb}"),
                                    lbl,
                                    cfg.ram_cache_mb == mb,
                                    palette,
                                    move |_, cx| {
                                        let mut next = c_rc.settings.local_engine_launch_config();
                                        next.ram_cache_mb = mb;
                                        c_rc.settings.set_local_engine_launch_config(&next);
                                        c_rc.reload_local_llama_config();
                                        cx.refresh_windows();
                                    },
                                )
                            })),
                    )
                    .child(field_label("Custom llama-server.exe Path (optional):", palette))
                    .child(themed_input_box(
                        palette,
                        Input::new(&inputs.local_server_exe),
                    ))
                    .child(field_label("External Server URL (optional — LAN Hub or loopback):", palette))
                    .child(themed_input_box(
                        palette,
                        Input::new(&inputs.local_external_url),
                    ))
                    .child(field_label("External Server Bearer Key (optional):", palette))
                    .child(themed_input_box(
                        palette,
                        Input::new(&inputs.local_external_api_key),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(action_pill_icon(
                                "gguf-apply-btn",
                                Some(IconName::Save),
                                "Apply & Reload GGUF Config",
                                true,
                                false,
                                palette,
                                move |_, cx| {
                                    let mut next =
                                        c_apply_llama.settings.local_engine_launch_config();
                                    next.server_exe_path =
                                        exe_in.read(cx).value().trim().to_string();
                                    next.external_url =
                                        url_in.read(cx).value().trim().to_string();
                                    next.external_api_key =
                                        ext_key_in.read(cx).value().trim().to_string();
                                    c_apply_llama
                                        .settings
                                        .set_local_engine_launch_config(&next);
                                    c_apply_llama.reload_local_llama_config();
                                    *write_recover(&probe_apply_llama) =
                                        Some(LocalEngineProbeSnapshot::probe(&c_apply_llama));
                                    let _ = c_apply_llama.ui_tx.send(
                                        UiNotification::StatusMessage(
                                            "Applied local GGUF engine configuration".into(),
                                        ),
                                    );
                                    cx.refresh_windows();
                                },
                            )),
                    )
                }),
        )
}

fn render_basalt_engine_body(
    card: Div,
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    probe: &LocalEngineProbeSnapshot,
) -> Div {
    let status = ctrl.local_llama.basalt_engine().status_snapshot();
    let cfg = ctrl.settings.local_engine_launch_config();
    let basalt_ctx_presets: &[(i32, &str)] = &[
        (0, "Auto"),
        (8192, "8k"),
        (16384, "16k"),
        (32768, "32k"),
        (65536, "65k"),
        (131072, "128k"),
    ];
    let line = hairline(palette);
    let c_save_basalt = ctrl.clone();
    let basalt_in = inputs.basalt_exe_path.clone();
    let basalt_pick_in = inputs.basalt_exe_path.clone();
    let c_pick_basalt = ctrl.clone();
    let probe_basalt = inputs.local_engine_probe.clone();
    let probe_basalt_pick = inputs.local_engine_probe.clone();

    card.child(render_engine_status_strip(ctrl, status, palette))
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(GestuRadius::CHIP))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(engine_status_row(
                    "Basalt / Adamant (basalt.exe)",
                    probe
                        .basalt_exe
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .as_deref(),
                    "Not detected. Auto-checks research\\adamant\\bin\\basalt.exe and PATH.",
                    palette,
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Runs packed .basalt MoE models with tiered VRAM, system RAM, and SSD expert offloading."),
                )
                .child(field_label("Context Window Size:", palette))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Auto uses 16K FP8 KV on Inkling packs; 64K+ enables elastic KV spill on GPU."),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(basalt_ctx_presets.iter().copied().map(|(ctx, lbl)| {
                            let c_ctx = ctrl.clone();
                            chip_pill(
                                format!("basalt-ctx-{ctx}"),
                                lbl,
                                cfg.ctx_size == ctx,
                                palette,
                                move |_, cx| {
                                    let mut next = c_ctx.settings.local_engine_launch_config();
                                    next.ctx_size = ctx;
                                    c_ctx.settings.set_local_engine_launch_config(&next);
                                    c_ctx.reload_local_llama_config();
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().flex_1().min_w(px(240.0)).child(themed_input_box(
                            palette,
                            Input::new(&inputs.basalt_exe_path),
                        )))
                        .child(action_pill_icon(
                            "basalt-pick-exe",
                            Some(IconName::FolderOpen),
                            "Browse...",
                            false,
                            false,
                            palette,
                            move |window, cx| {
                                let basalt_pick_in = basalt_pick_in.clone();
                                let c_pick_basalt = c_pick_basalt.clone();
                                let probe_basalt_pick = probe_basalt_pick.clone();
                                let win_handle = window.window_handle();
                                crate::dialogs::run(
                                    cx,
                                    || {
                                        rfd::FileDialog::new()
                                            .add_filter("Basalt Executable", &["exe"])
                                            .set_title("Select basalt.exe")
                                            .pick_file()
                                    },
                                    move |path, cx| {
                                        let s = path.display().to_string();
                                        c_pick_basalt.settings.set_basalt_exe_path(&s);
                                        c_pick_basalt.reload_local_llama_config();
                                        let _ = win_handle.update(cx, |_, window, cx| {
                                            basalt_pick_in.update(cx, |st, c| {
                                                st.set_value(s.clone(), window, c)
                                            });
                                        });
                                        *write_recover(&probe_basalt_pick) =
                                            Some(LocalEngineProbeSnapshot::probe(&c_pick_basalt));
                                        let _ = c_pick_basalt.ui_tx.send(
                                            UiNotification::StatusMessage(format!(
                                                "Saved basalt.exe path: {s}"
                                            )),
                                        );
                                    },
                                );
                            },
                        ))
                        .child(action_pill_icon(
                            "basalt-save-btn",
                            Some(IconName::Save),
                            "Save Path",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                let val = basalt_in.read(cx).value().trim().to_string();
                                c_save_basalt.settings.set_basalt_exe_path(&val);
                                c_save_basalt.reload_local_llama_config();
                                *write_recover(&probe_basalt) =
                                    Some(LocalEngineProbeSnapshot::probe(&c_save_basalt));
                                let _ = c_save_basalt.ui_tx.send(UiNotification::StatusMessage(
                                    if val.is_empty() {
                                        "Cleared custom basalt.exe path (using auto-detect)".into()
                                    } else {
                                        format!("Saved basalt.exe path: {val}")
                                    },
                                ));
                                cx.refresh_windows();
                            },
                        )),
                ),
        )
}

fn render_safetensors_engine_body(
    card: Div,
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    probe: &LocalEngineProbeSnapshot,
) -> Div {
    let status = ctrl.local_llama.safetensors_engine().status_snapshot();
    let line = hairline(palette);
    let c_save_st = ctrl.clone();
    let st_in = inputs.safetensors_runtime_cmd.clone();
    let probe_st = inputs.local_engine_probe.clone();

    let st_detected_label = match &probe.safetensors_runtime {
        Some(SafeTensorsRuntime::MistralRs(p)) => {
            Some(format!("mistralrs-server ({})", p.display()))
        }
        Some(SafeTensorsRuntime::Vllm(p)) => Some(format!("vLLM ({})", p.display())),
        Some(SafeTensorsRuntime::Sglang(p)) => Some(format!("SGLang ({})", p.display())),
        Some(SafeTensorsRuntime::Transformers(p)) => {
            Some(format!("transformers ({})", p.display()))
        }
        Some(SafeTensorsRuntime::CustomCommand(cmd)) => Some(format!("Custom: {cmd}")),
        None => None,
    };

    card.child(render_engine_status_strip(ctrl, status, palette))
        .child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(GestuRadius::CHIP))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(engine_status_row(
                    "SafeTensors Runtime (HF Directories)",
                    st_detected_label.as_deref(),
                    "No SafeTensors runner detected (checked mistralrs-server.exe, vllm, sglang, transformers).",
                    palette,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().flex_1().min_w(px(240.0)).child(themed_input_box(
                            palette,
                            Input::new(&inputs.safetensors_runtime_cmd),
                        )))
                        .child(action_pill_icon(
                            "safetensors-save-btn",
                            Some(IconName::Save),
                            "Save Command",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                let val = st_in.read(cx).value().trim().to_string();
                                c_save_st.settings.set_safetensors_runtime_cmd(&val);
                                c_save_st.reload_local_llama_config();
                                *write_recover(&probe_st) =
                                    Some(LocalEngineProbeSnapshot::probe(&c_save_st));
                                let _ = c_save_st.ui_tx.send(UiNotification::StatusMessage(
                                    if val.is_empty() {
                                        "Cleared custom SafeTensors command (using auto-detect)"
                                            .into()
                                    } else {
                                        format!("Saved SafeTensors runtime command: {val}")
                                    },
                                ));
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_to_hsla(palette.surface_container_lowest))
                        .border_1()
                        .border_color(line)
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .child(icon(
                            IconName::Info,
                            px(14.0),
                            argb_to_hsla(palette.secondary),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(11.5))
                                .line_height(px(16.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Runs Hugging Face SafeTensors folders in place with mistralrs-server.exe or a compatible runner using {model} and {port}."),
                        ),
                ),
        )
}

fn engine_status_row(
    title: &str,
    detected: Option<&str>,
    missing_hint: &str,
    palette: &GestuPalette,
) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title.to_string()),
                )
                .child(if detected.is_some() {
                    status_badge(
                        "Detected",
                        Some(IconName::CircleCheck),
                        BadgeTone::Ok,
                        palette,
                    )
                } else {
                    status_badge(
                        "Not detected",
                        Some(IconName::CircleAlert),
                        BadgeTone::Warn,
                        palette,
                    )
                }),
        )
        .child(
            div()
                .truncate()
                .text_size(px(11.5))
                .font_family("JetBrains Mono")
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(detected.unwrap_or(missing_hint).to_string()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_selected_engine_matches_model_format() {
        assert_eq!(
            resolve_selected_engine(None, None),
            SelectedLocalEngine::None
        );
        assert_eq!(
            resolve_selected_engine(None, Some(LocalModelFormat::Gguf)),
            SelectedLocalEngine::Gguf
        );
        assert_eq!(
            resolve_selected_engine(None, Some(LocalModelFormat::Basalt)),
            SelectedLocalEngine::Basalt
        );
        assert_eq!(
            resolve_selected_engine(None, Some(LocalModelFormat::SafeTensors)),
            SelectedLocalEngine::SafeTensors
        );
    }
}
