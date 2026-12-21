//! Android-parity redesigned Settings workspace (`CategoryRail`, cross-category `SettingsSearch`,
//! Cinzel page headers, 16 px card plates, real pill switches, 3-group visual `ThemeTile` gallery,
//! unified GGUF/Basalt/SafeTensors local engines, encrypted `.gss1` backups, Claude Desktop MCP
//! import, and Gestu website updater).

pub mod backup_crypto;
mod components;
pub(crate) use components::{action_pill, action_pill_icon, chip_pill, themed_textarea_box};
mod experimental_auth_panel;
mod hub;
mod memory_panel;
mod project_card;
mod rail;
pub mod search;
mod sections_core;
mod sections_local_ai;
mod sections_platform;
mod sections_services;
mod sync_panel;
mod theme_picker;

use crate::turn_runtime::{read_recover, write_recover};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use std::{cell::RefCell, rc::Rc};

use gestu_storage::import_export::ImportSection;
use gpui_kit::Focusable;
use gpui_kit::component::input::{Input, InputState, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    App, AppContext as _, Entity, InteractiveElement as _, IntoElement, ParentElement,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::state::{AppController, SettingsSection};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla};
use crate::ui::tokens::GestuRadius;

use rail::render_category_rail;
use search::render_search_results;
use sections_core::{render_agent, render_general, render_theme, render_voice};
use sections_local_ai::{LocalEngineProbeSnapshot, render_local_ai};
use sections_platform::{
    UpdateUiState, render_developer, render_integrations, render_skills, render_tools,
};
use sections_services::render_services;

#[cfg(test)]
pub use search::{
    SettingsSearchEntry, search_settings, section_matches_query, static_search_entries,
};

const HIGHLIGHT_RING_DURATION: Duration = Duration::from_secs(4);

pub struct SettingsInputs {
    highlighted_card: Rc<RefCell<Option<(String, Instant, components::CardTarget)>>>,
    pub(crate) search_session: Arc<RwLock<search::SearchSession>>,
    scrolls: RefCell<BTreeMap<String, gpui_kit::ScrollHandle>>,
    pub search: Entity<InputState>,
    pub shared_folder_path: Entity<InputState>,
    provider: sections_services::ProviderSlot,
    pub local_server_exe: Entity<InputState>,
    pub local_external_url: Entity<InputState>,
    pub local_external_api_key: Entity<InputState>,
    pub basalt_exe_path: Entity<InputState>,
    pub safetensors_runtime_cmd: Entity<InputState>,
    pub pro_key: Entity<InputState>,
    pub soul_editor: Entity<TextareaState>,
    pub heartbeat_prompt: Entity<TextareaState>,
    pub voice_agent_persona: Entity<TextareaState>,
    /// Shared inline editor for one active memory / daily-log entry at a time.
    pub memory_edit_input: Entity<TextareaState>,
    memory_panel: Arc<RwLock<memory_panel::MemoryPanel>>,
    sync_panel: Arc<RwLock<sync_panel::Panel>>,
    pub email_address: Entity<InputState>,
    pub email_password: Entity<InputState>,
    pub chrome_debug_port: Entity<InputState>,
    pub chrome_exe_path: Entity<InputState>,
    pub chrome_probe_status: Arc<RwLock<Option<crate::chrome_cdp::ChromeProbeStatus>>>,
    pub mcp_name: Entity<InputState>,
    pub mcp_url: Entity<InputState>,
    pub mcp_cmd: Entity<InputState>,
    pub mcp_args: Entity<InputState>,
    pub mcp_transport_stdio: Arc<RwLock<bool>>,
    /// Services: open state of the "Add provider" dropdown panel.
    pub provider_add_open: Arc<RwLock<bool>>,
    /// Integrations/MCP: open state of the "Add popular server" dropdown panel.
    pub mcp_preset_open: Arc<RwLock<bool>>,
    /// Local AI: Local Models / Engine cards start expanded; advanced flags start collapsed.
    pub local_models_open: Arc<RwLock<bool>>,
    hub_query: Entity<InputState>,
    hub: Arc<hub::Downloads>,
    pub voice_models_open: Arc<RwLock<bool>>,
    pub voice_persona_open: Arc<RwLock<bool>>,
    pub local_engines_open: Arc<RwLock<bool>>,
    pub local_advanced_open: Arc<RwLock<bool>>,
    pub backup_sections: Arc<RwLock<BTreeSet<ImportSection>>>,
    pub backup_passphrase: Entity<InputState>,
    pub custom_canvas_hex: Entity<InputState>,
    pub custom_primary: Entity<InputState>,
    pub custom_secondary: Entity<InputState>,
    pub custom_bg: Entity<InputState>,
    pub rail_collapsed: Arc<RwLock<bool>>,
    pub update_state: Arc<RwLock<UpdateUiState>>,
    pub pairing_info: Arc<RwLock<Option<String>>>,
    pub local_engine_probe: Arc<RwLock<Option<LocalEngineProbeSnapshot>>>,
    pub runtime_install_status: Arc<RwLock<Option<String>>>,
    pub runtime_installing: Arc<std::sync::atomic::AtomicBool>,
    model_fit: Arc<RwLock<Option<sections_local_ai::ModelFitPreview>>>,
    hardware_report: Arc<RwLock<Option<sections_local_ai::HardwareReportPreview>>>,
    /// Per-slider drag state (`components::settings_slider`), keyed by slider id.
    /// Must live here (not in a render-local Arc) so a drag survives the
    /// re-render that every quantized step triggers.
    pub slider_drags: Arc<RwLock<BTreeMap<String, components::SharedSliderDragState>>>,
    /// Which settings dropdown panel is open (`Some("voice")` / `Some("ui-scale")`),
    /// or `None`. Single slot: at most one dropdown panel open at a time.
    pub open_dropdown: Arc<RwLock<Option<&'static str>>>,
}

impl SettingsInputs {
    pub fn new(ctrl: &AppController, window: &mut Window, cx: &mut App) -> Self {
        let local_cfg = ctrl.settings.local_engine_launch_config();
        let basalt_initial = ctrl.settings.basalt_exe_path();
        let safetensors_initial = ctrl.settings.safetensors_runtime_cmd();
        let soul_initial = ctrl.settings.soul_text();
        let hb_prompt_initial = ctrl.heartbeat_store.prompt();
        let voice_persona_initial = ctrl.settings.voice_agent_persona();

        let soul_editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 10)
                .placeholder("System Soul / persona instructions...")
        });
        soul_editor.update(cx, |s, c| s.set_value(soul_initial, window, c));

        let heartbeat_prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Optional custom Heartbeat check-in instructions...")
        });
        heartbeat_prompt.update(cx, |s, c| s.set_value(hb_prompt_initial, window, c));

        let voice_agent_persona = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Voice style for conversation and spoken replies...")
        });
        voice_agent_persona.update(cx, |s, c| s.set_value(voice_persona_initial, window, c));

        let memory_edit_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Edit memory...")
        });

        let all_backup: BTreeSet<ImportSection> = ImportSection::ALL.iter().copied().collect();

        Self {
            search_session: Default::default(),
            scrolls: Default::default(),
            search: cx.new(|cx| InputState::new(window, cx).placeholder("Search all settings...")),
            shared_folder_path: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(r#"Paste folder path (e.g. "C:\Users\you\Projects")..."#)
            }),
            provider: Default::default(),
            local_server_exe: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(local_cfg.server_exe_path)
                    .placeholder(r#"Optional llama-server.exe path (auto-detected if blank)"#)
            }),
            local_external_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(local_cfg.external_url)
                    .placeholder("Optional local server URL (for example http://127.0.0.1:8089)")
            }),
            local_external_api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(local_cfg.external_api_key)
                    .masked(true)
                    .placeholder("Optional Bearer API key for LAN Hub / external server")
            }),
            basalt_exe_path: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(basalt_initial)
                    .placeholder(r#"Optional basalt.exe path (auto-detects research\adamant\bin\basalt.exe)"#)
            }),
            safetensors_runtime_cmd: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(safetensors_initial)
                    .placeholder("Optional SafeTensors runner command (e.g. mistralrs-server.exe, vllm, or custom)")
            }),
            pro_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("GESTU-XXXXX-XXXXX-XXXXX-XXXXX, GESTU1...., or sk-...")
            }),
            soul_editor,
            heartbeat_prompt,
            voice_agent_persona,
            memory_edit_input,
            memory_panel: Arc::default(),
            sync_panel: Arc::default(),
            email_address: cx.new(|cx| {
                InputState::new(window, cx).placeholder("you@example.com (detect mail server settings)")
            }),
            email_password: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("App Password / IMAP-SMTP Password")
            }),
            chrome_debug_port: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.chrome_debug_port().to_string())
                    .placeholder("9222")
            }),
            chrome_exe_path: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.chrome_exe_path())
                    .placeholder(r#"Optional chrome.exe path (auto-detected if blank)"#)
            }),
            chrome_probe_status: Arc::new(RwLock::new(None)),
            mcp_name: cx.new(|cx| InputState::new(window, cx).placeholder("Server Name")),
            mcp_url: cx.new(|cx| InputState::new(window, cx).placeholder("https://.../mcp")),
            mcp_cmd: cx
                .new(|cx| InputState::new(window, cx).placeholder("Command (e.g. npx, uvx, python)")),
            mcp_args: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Args (e.g. -y @modelcontextprotocol/server)")
            }),
            mcp_transport_stdio: Arc::new(RwLock::new(false)),
            provider_add_open: Arc::new(RwLock::new(false)),
            mcp_preset_open: Arc::new(RwLock::new(false)),
            local_models_open: Arc::new(RwLock::new(true)),
            hub_query: cx.new(|cx| InputState::new(window, cx).placeholder("owner/model or a Hugging Face GGUF link")),
            hub: Arc::default(),
            voice_models_open: Arc::new(RwLock::new(false)),
            voice_persona_open: Arc::new(RwLock::new(false)),
            local_engines_open: Arc::new(RwLock::new(true)),
            local_advanced_open: Arc::new(RwLock::new(false)),
            backup_sections: Arc::new(RwLock::new(all_backup)),
            backup_passphrase: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("Backup passphrase for AES-256-GCM .gss1 encryption")
            }),
            custom_canvas_hex: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.custom_canvas_hex())
                    .placeholder("#161821")
            }),
            custom_primary: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.custom_theme_primary_hex())
                    .placeholder("#64B2FF")
            }),
            custom_secondary: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.custom_theme_secondary_hex())
                    .placeholder("#7CE8B4")
            }),
            custom_bg: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(ctrl.settings.custom_theme_background_hex())
                    .placeholder("#10131A")
            }),
            rail_collapsed: Arc::new(RwLock::new(false)),
            highlighted_card: Default::default(),
            update_state: Arc::new(RwLock::new(UpdateUiState::Idle)),
            pairing_info: Arc::new(RwLock::new(None)),
            local_engine_probe: Arc::new(RwLock::new(None)),
            runtime_install_status: Arc::new(RwLock::new(None)),
            runtime_installing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            model_fit: Arc::new(RwLock::new(None)),
            hardware_report: Arc::new(RwLock::new(None)),
            slider_drags: Arc::new(RwLock::new(BTreeMap::new())),
            open_dropdown: Arc::new(RwLock::new(None)),
        }
    }

    pub fn edit_api_provider(
        &self,
        ctrl: &AppController,
        service: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.provider.start(ctrl, service, window, cx);
    }

    pub fn open_card(&self, id: &str) {
        *write_recover(&self.search_session) = search::SearchSession {
            pending: search::static_search_entries()
                .into_iter()
                .find(|hit| hit.card_id == id),
            previous: None,
        };
    }

    fn prepare_destination(
        &self,
        ctrl: &AppController,
        scroll: &gpui_kit::ScrollHandle,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(hit) = write_recover(&self.search_session).pending.take() else {
            return;
        };
        use search::card_ids::*;
        match search::expansion(&hit.card_id) {
            Some(LOCAL_VOICE) => *write_recover(&self.voice_models_open) = true,
            Some(SERVICES_LOCAL_MODELS) => *write_recover(&self.local_models_open) = true,
            Some(SERVICES_LOCAL_ENGINES) => {
                *write_recover(&self.local_engines_open) = true;
                *write_recover(&self.local_advanced_open) = true;
            }
            Some(SERVICES_PROVIDERS) => {
                if let Some(id) = hit.id.strip_prefix("dyn-svc-") {
                    self.provider.reveal(ctrl, id, window, cx);
                    *write_recover(&self.provider_add_open) = false;
                } else if read_recover(&self.search_session).previous.is_some() {
                    *write_recover(&self.provider_add_open) = true;
                }
            }
            _ => {}
        }
        let destination = search::destination_id(&hit);
        let target = components::CardTarget::jump(
            scroll.clone(),
            search::focus_control(&hit.card_id),
            hit.title,
            window,
            cx,
        );
        *self.highlighted_card.borrow_mut() = Some((destination, Instant::now(), target));
    }

    pub fn is_highlighted(&self, card_id: &str) -> components::CardTarget {
        if let Some((id, at, target)) = self.highlighted_card.borrow().as_ref()
            && id == card_id
        {
            let mut target = target.clone();
            target.highlighted = at.elapsed() < HIGHLIGHT_RING_DURATION;
            target
        } else {
            false.into()
        }
    }
}

/// Strips surrounding quotes copied from Windows Explorer "Copy as path".
pub fn strip_explorer_quotes(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].trim().to_string()
    } else {
        t.to_string()
    }
}

/// Splits a stdio MCP argument string respecting basic quoted substrings.
pub fn parse_stdio_args(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quote: Option<char> = None;
    for ch in raw.chars() {
        match in_quote {
            Some(q) if ch == q => {
                in_quote = None;
            }
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => {
                in_quote = Some(ch);
            }
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

pub(crate) fn categorize_tool(tool_id: &str) -> &'static str {
    if tool_id.starts_with("fs_") || tool_id.contains("file") || tool_id.contains("patch") {
        "Files & Workspace"
    } else if tool_id.starts_with("browser_") {
        "Browser Control"
    } else if tool_id.starts_with("bg_")
        || tool_id.contains("shell")
        || tool_id.contains("powershell")
    {
        "Shell & Terminal"
    } else if tool_id.starts_with("desktop_") {
        "Desktop Control"
    } else if gestu_tools::registry::ToolPolicy::personal_source(tool_id).is_some() {
        "Calendar & Contacts · Gestu only"
    } else if tool_id.contains("email") {
        "Email"
    } else if tool_id.contains("skill") {
        "Skills"
    } else if tool_id.starts_with("web_") || tool_id.contains("fetch") || tool_id.contains("url") {
        "Web & Network"
    } else if tool_id.contains("memory") || tool_id.contains("soul") || tool_id.contains("learning")
    {
        "Memory & Soul"
    } else if tool_id.contains("task")
        || tool_id.contains("schedule")
        || tool_id.contains("commitment")
        || tool_id.contains("remind")
    {
        "Automation & Commitments"
    } else {
        "System & Utilities"
    }
}

pub fn render_settings(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    status_banner: Option<&str>,
    win_width_px: f32,
    window: &mut Window,
    cx_app: &mut App,
) -> impl IntoElement {
    let active_section = *read_recover(&ctrl.active_settings_section);
    if active_section == SettingsSection::Services {
        inputs.provider.sync(ctrl, window, cx_app);
    }
    let query = inputs.search.read(cx_app).value().trim().to_string();
    let is_searching = !query.is_empty();
    let (in_rail, in_content) =
        search::search_fields(win_width_px, *read_recover(&inputs.rail_collapsed));
    let scroll_id = if is_searching {
        "settings-search-results".into()
    } else {
        format!("settings-{active_section:?}")
    };
    let scroll = inputs
        .scrolls
        .borrow_mut()
        .entry(scroll_id.clone())
        .or_default()
        .clone();
    if !is_searching {
        inputs.prepare_destination(ctrl, &scroll, window, cx_app);
    }
    let has_previous = read_recover(&inputs.search_session).previous.is_some();

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_row()
        .bg(argb_to_hsla(palette.background))
        // Collapsible CategoryRail (240px expanded / 68px collapsed)
        .child(render_category_rail(
            ctrl,
            palette,
            inputs,
            active_section,
            is_searching,
            !in_rail,
        ))
        // Give every category and search results their own scroll state.
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .when(in_content, |el| {
                    el.child(div().w_full().px(px(12.)).py(px(8.)).flex_shrink_0().child(
                        components::themed_input_box(
                            palette,
                            Input::new(&inputs.search).cleanable(true),
                        ),
                    ))
                })
                .when(!is_searching && has_previous, |el| {
                    let search = inputs.search.clone();
                    let session = inputs.search_session.clone();
                    let highlight = inputs.highlighted_card.clone();
                    el.child(div().flex().px(px(12.)).py(px(4.)).flex_shrink_0().child(
                        components::action_pill(
                            "settings-back-results",
                            "Back to results",
                            false,
                            false,
                            palette,
                            move |window, cx| {
                                let query = write_recover(&session).resume();
                                if let Some(query) = query {
                                    *highlight.borrow_mut() = None;
                                    search.update(cx, |s, c| s.set_value(query, window, c));
                                    search.read(cx).focus_handle(cx).focus(window, cx);
                                    cx.refresh_windows();
                                }
                            },
                        ),
                    ))
                })
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(
                            div()
                                .id(gpui_kit::SharedString::from(scroll_id))
                                .size_full()
                                .overflow_y_scroll()
                                .track_scroll(&scroll)
                                .child(
                                    div().w_full().flex().flex_col().items_center().child(
                                        div()
                                            .w_full()
                                            .max_w(px(940.0))
                                            .p(px(if in_content { 12.0 } else { 24.0 }))
                                            .flex()
                                            .flex_col()
                                            .gap(px(16.0))
                                            .when_some(
                                                status_banner.map(str::to_string),
                                                |el, msg| {
                                                    el.child(
                                                        div()
                                                            .w_full()
                                                            .min_w_0()
                                                            .px(px(14.0))
                                                            .py(px(10.0))
                                                            .rounded(px(GestuRadius::CHIP))
                                                            .border_1()
                                                            .border_color(argb_alpha(
                                                                palette.primary,
                                                                0.38,
                                                            ))
                                                            .bg(argb_to_hsla(
                                                                palette.primary_container,
                                                            ))
                                                            .text_size(px(13.0))
                                                            .text_color(argb_to_hsla(
                                                                palette.on_primary_container,
                                                            ))
                                                            .child(msg),
                                                    )
                                                },
                                            )
                                            .child(if is_searching {
                                                render_search_results(ctrl, palette, inputs, &query)
                                                    .into_any_element()
                                            } else {
                                                match active_section {
                                                    SettingsSection::General => {
                                                        render_general(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                    SettingsSection::Theme => {
                                                        render_theme(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                    SettingsSection::Services => {
                                                        render_services(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                    SettingsSection::LocalAi => {
                                                        render_local_ai(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                    SettingsSection::Agent => {
                                                        render_agent(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                    SettingsSection::Voice => {
                                                        render_voice(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                    SettingsSection::Tools => {
                                                        render_tools(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                    SettingsSection::Integrations => {
                                                        render_integrations(
                                                            ctrl, palette, inputs, cx_app,
                                                        )
                                                        .into_any_element()
                                                    }
                                                    SettingsSection::Skills => {
                                                        render_skills(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                    SettingsSection::Developer => {
                                                        render_developer(ctrl, palette, inputs)
                                                            .into_any_element()
                                                    }
                                                }
                                            }),
                                    ),
                                ),
                        )
                        .vertical_scrollbar(&scroll),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_settings_search_matches_section_keywords() {
        assert!(section_matches_query(
            SettingsSection::General,
            "General",
            "shared"
        ));
        assert!(section_matches_query(
            SettingsSection::General,
            "General",
            "privacy"
        ));
        assert!(section_matches_query(
            SettingsSection::General,
            "General",
            "gss1"
        ));
        assert!(section_matches_query(
            SettingsSection::Services,
            "Services",
            "openai"
        ));
        assert!(section_matches_query(
            SettingsSection::LocalAi,
            "Local AI",
            "gguf"
        ));
        assert!(section_matches_query(
            SettingsSection::LocalAi,
            "Local AI",
            "basalt"
        ));
        assert!(section_matches_query(
            SettingsSection::LocalAi,
            "Local AI",
            "safetensors"
        ));
        assert!(section_matches_query(
            SettingsSection::Voice,
            "Voice & Audio",
            "tts"
        ));
        assert!(section_matches_query(
            SettingsSection::Integrations,
            "Integrations",
            "imap"
        ));
        assert!(section_matches_query(
            SettingsSection::Integrations,
            "Integrations",
            "mcp"
        ));
        assert!(section_matches_query(
            SettingsSection::Tools,
            "Tools & Permissions",
            "admin"
        ));
        assert!(section_matches_query(
            SettingsSection::Developer,
            "Developer & Diagnostics",
            "updates"
        ));
        assert!(!section_matches_query(
            SettingsSection::Voice,
            "Voice & Audio",
            "imap"
        ));
    }

    #[test]
    fn cross_category_search_groups_in_rail_order_and_supports_dynamic_entries() {
        let mut entries = static_search_entries();
        entries.push(SettingsSearchEntry {
            id: "dyn-mcp-context7".into(),
            card_id: search::card_ids::INTEGRATIONS_MCP.into(),
            section: SettingsSection::Integrations,
            title: "Context7".into(),
            subtitle: "HTTP MCP server · https://mcp.context7.com/mcp".into(),
            keywords: "mcp server context7 docs".into(),
            is_dynamic: true,
        });
        entries.push(SettingsSearchEntry {
            id: "dyn-local-inkling".into(),
            card_id: search::card_ids::SERVICES_LOCAL_MODELS.into(),
            section: SettingsSection::LocalAi,
            title: "Inkling-2-Mini-NVFP4-q8".into(),
            subtitle: "Local Basalt model · Inkling-2-Mini-NVFP4-q8.basalt".into(),
            keywords: "local model basalt inkling nvfp4".into(),
            is_dynamic: true,
        });

        let dyn_groups = search_settings(&entries, "context7");
        assert_eq!(dyn_groups.len(), 1);
        assert_eq!(dyn_groups[0].section, SettingsSection::Integrations);
        assert_eq!(dyn_groups[0].hits[0].title, "Context7");

        let basalt_groups = search_settings(&entries, "basalt");
        assert_eq!(basalt_groups.len(), 1);
        assert_eq!(basalt_groups[0].section, SettingsSection::LocalAi);
        assert!(
            basalt_groups[0]
                .hits
                .iter()
                .any(|h| h.title.contains("Inkling-2-Mini"))
        );

        // Multi-category query preserves SettingsSection::ALL rail order
        let multi = search_settings(&entries, "local");
        assert!(multi.len() >= 2);
        let order_indices: Vec<usize> = multi
            .iter()
            .map(|g| {
                SettingsSection::ALL
                    .iter()
                    .position(|(s, _)| *s == g.section)
                    .unwrap()
            })
            .collect();
        let mut sorted = order_indices.clone();
        sorted.sort();
        assert_eq!(order_indices, sorted);
    }

    #[test]
    fn strip_explorer_quotes_and_parse_stdio_args_work() {
        assert_eq!(
            strip_explorer_quotes(r#"  "C:\Users\Alice\My Projects"  "#),
            r"C:\Users\Alice\My Projects"
        );
        assert_eq!(strip_explorer_quotes(r"D:\Work"), r"D:\Work");

        assert_eq!(
            parse_stdio_args(r#"-y "@modelcontextprotocol/server-filesystem" "C:\My Docs""#),
            vec![
                "-y".to_string(),
                "@modelcontextprotocol/server-filesystem".to_string(),
                r"C:\My Docs".to_string()
            ]
        );
    }
}
