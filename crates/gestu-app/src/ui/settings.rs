use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Utc;
use gestu_llm::catalog::service_by_id;
use gestu_llm::local_llama::LocalEngineState;
use gestu_llm::pricing::format_cost_usd;
use gestu_llm::stream::ThinkingDepth;
use gestu_storage::email::{EmailAccountConfig, detect_email_provider};
use gestu_storage::import_export::{ImportSection, export_to_json, import_from_json};
use gestu_storage::memory::{DailyMemoryLogStore, MemoryConsentQueueStore};
use gestu_storage::models::{
    CanvasBackground, LocalEngineLaunchConfig, McpServerConfig, McpTransportType, ThemeMode,
};
use gestu_storage::settings::DEFAULT_SOUL;
use gestu_tools::mcp::manager::McpServerStatus;
use gestu_tools::skills::SkillSource;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    App, AppContext as _, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::state::{AppController, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline, palette_for};

pub struct SettingsInputs {
    pub search: Entity<InputState>,
    pub shared_folder_path: Entity<InputState>,
    pub provider_api_key: Entity<InputState>,
    pub provider_model: Entity<InputState>,
    pub provider_base_url: Entity<InputState>,
    pub local_server_exe: Entity<InputState>,
    pub local_external_url: Entity<InputState>,
    pub pro_key: Entity<InputState>,
    pub soul_editor: Entity<TextareaState>,
    pub heartbeat_prompt: Entity<TextareaState>,
    pub email_address: Entity<InputState>,
    pub email_password: Entity<InputState>,
    pub mcp_name: Entity<InputState>,
    pub mcp_url: Entity<InputState>,
    pub mcp_cmd: Entity<InputState>,
    pub mcp_args: Entity<InputState>,
    pub mcp_transport_stdio: Arc<RwLock<bool>>,
    pub backup_sections: Arc<RwLock<BTreeSet<ImportSection>>>,
    pub custom_canvas_hex: Entity<InputState>,
    pub custom_primary: Entity<InputState>,
    pub custom_secondary: Entity<InputState>,
    pub custom_bg: Entity<InputState>,
}

impl SettingsInputs {
    pub fn new(ctrl: &AppController, window: &mut Window, cx: &mut App) -> Self {
        let active_inst = ctrl.active_service_instance();
        let (init_key, init_model, init_base) = if let Some(inst) = active_inst {
            (
                ctrl.settings.instance_api_key(&inst.instance_id),
                ctrl.settings.instance_model_id(&inst.instance_id),
                ctrl.settings.instance_base_url(&inst.instance_id),
            )
        } else {
            (String::new(), String::new(), String::new())
        };

        let local_cfg = ctrl.settings.local_engine_launch_config();
        let soul_initial = ctrl.settings.soul_text();
        let hb_prompt_initial = ctrl.heartbeat_store.prompt();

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

        let all_backup: BTreeSet<ImportSection> = ImportSection::ALL.iter().copied().collect();

        Self {
            search: cx.new(|cx| InputState::new(window, cx).placeholder("Search all settings...")),
            shared_folder_path: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(r#"Paste folder path (e.g. "C:\Users\you\Projects")..."#)
            }),
            provider_api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(init_key)
                    .masked(true)
                    .placeholder("API Key")
            }),
            provider_model: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(init_model)
                    .placeholder("Model ID")
            }),
            provider_base_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(init_base)
                    .placeholder("Custom Base URL (optional)")
            }),
            local_server_exe: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(local_cfg.server_exe_path)
                    .placeholder(r#"Optional llama-server.exe path (auto-detected if blank)"#)
            }),
            local_external_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(local_cfg.external_url)
                    .placeholder("Optional external loopback URL (e.g. http://127.0.0.1:8080)")
            }),
            pro_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("GESTU-XXXXX-XXXXX-XXXXX-XXXXX, GESTU1...., or sk-...")
            }),
            soul_editor,
            heartbeat_prompt,
            email_address: cx.new(|cx| {
                InputState::new(window, cx).placeholder("you@gmail.com (auto-detects IMAP/SMTP)")
            }),
            email_password: cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder("App Password / IMAP-SMTP Password")
            }),
            mcp_name: cx.new(|cx| InputState::new(window, cx).placeholder("Server Name")),
            mcp_url: cx.new(|cx| InputState::new(window, cx).placeholder("https://.../mcp")),
            mcp_cmd: cx
                .new(|cx| InputState::new(window, cx).placeholder("Command (e.g. npx, uvx, python)")),
            mcp_args: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Args (e.g. -y @modelcontextprotocol/server)")
            }),
            mcp_transport_stdio: Arc::new(RwLock::new(false)),
            backup_sections: Arc::new(RwLock::new(all_backup)),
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
        }
    }
}

/// Deep search matcher checking both section title and rich per-section keywords.
pub fn section_matches_query(section: SettingsSection, label: &str, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    if label.to_ascii_lowercase().contains(&q) {
        return true;
    }
    let keywords: &[&str] = match section {
        SettingsSection::General => &[
            "shared", "folder", "workspace", "default", "primary", "read-only", "privacy",
            "total privacy", "offline", "thinking", "tool runs", "stats", "telemetry", "dry-run",
            "dry run", "full access", "turbo", "startup", "windows", "autostart", "backup",
            "export", "import", "json",
        ],
        SettingsSection::Theme => &[
            "theme", "canvas", "color", "dark", "light", "oled", "scale", "ui scale", "zoom",
            "font", "custom", "hex", "background", "appearance",
        ],
        SettingsSection::Services => &[
            "provider", "model", "api key", "fallback", "order", "gguf", "llama", "llama-server",
            "local", "litert", "gpu", "flash", "kv", "context", "ctx", "idle", "unload", "free",
            "managed", "cloud", "pro", "licence", "license", "quota", "openai", "anthropic",
            "gemini", "deepseek", "openrouter",
        ],
        SettingsSection::Agent => &[
            "agent", "soul", "persona", "prompt", "memory", "daily", "consent", "heartbeat",
            "schedule", "scheduled", "task", "cron", "automation", "active hours", "interval",
        ],
        SettingsSection::Voice => &[
            "voice", "audio", "tts", "speech", "speak", "read aloud", "speed", "pitch", "stt",
            "dictation", "microphone", "mic",
        ],
        SettingsSection::Tools => &[
            "tool", "permission", "confirm", "destructive", "admin", "administrator", "elevation",
            "uac", "root", "unattended", "trust", "audit", "ledger", "shell", "desktop", "fs",
        ],
        SettingsSection::Integrations => &[
            "integration", "email", "imap", "smtp", "gmail", "outlook", "mail", "mcp", "stdio",
            "http", "claude desktop", "stderr", "preset", "server",
        ],
        SettingsSection::Skills => &[
            "skill", "skill.md", "bundled", "workspace", "slash", "trigger", "install",
        ],
        SettingsSection::Developer => &[
            "developer", "diagnostics", "log", "logs", "usage", "cost", "token", "tokens",
            "telemetry", "onboarding", "firstnight", "wizard", "replay", "export",
        ],
    };
    keywords.iter().any(|kw| kw.contains(&q) || q.contains(kw))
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

fn categorize_tool(tool_id: &str) -> &'static str {
    if tool_id.starts_with("fs_") || tool_id.contains("file") || tool_id.contains("patch") {
        "Files & Workspace"
    } else if tool_id.contains("shell") || tool_id.contains("powershell") {
        "Shell & Terminal"
    } else if tool_id.starts_with("desktop_") {
        "Desktop Control"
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

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn render_settings(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    status_banner: Option<&str>,
    cx_app: &App,
) -> impl IntoElement {
    let active_section = *ctrl.active_settings_section.read().expect("sec");
    let query = inputs.search.read(cx_app).value().trim().to_ascii_lowercase();
    let line = hairline(palette);

    let visible_sections: Vec<(SettingsSection, &'static str)> = SettingsSection::ALL
        .iter()
        .copied()
        .filter(|(sec, label)| section_matches_query(*sec, label, &query))
        .collect();

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_row()
        .bg(argb_to_hsla(palette.background))
        // Left Settings Rail (9 Mobile Settings IA Tabs + Deep Search)
        .child(
            div()
                .w(px(232.0))
                .flex_shrink_0()
                .h_full()
                .px(px(12.0))
                .py(px(16.0))
                .border_r_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .px(px(6.0))
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child("Settings"),
                )
                .child(
                    div()
                        .w_full()
                        .rounded(px(10.0))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .px(px(8.0))
                        .py(px(1.0))
                        .child(
                            Input::new(&inputs.search)
                                .appearance(false)
                                .bordered(false)
                                .cleanable(true),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .when(visible_sections.is_empty(), |el| {
                            el.child(
                                div()
                                    .px(px(8.0))
                                    .py(px(10.0))
                                    .text_size(px(12.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("No matching settings."),
                            )
                        })
                        .children(visible_sections.into_iter().map(|(sec, label)| {
                            let c = ctrl.clone();
                            let is_cur = active_section == sec;
                            let mut row = div()
                                .id(SharedString::from(format!("sec-{label}")))
                                .cursor_pointer()
                                .w_full()
                                .px(px(10.0))
                                .py(px(8.0))
                                .rounded(px(8.0))
                                .text_size(px(13.0))
                                .on_click(move |_, _, cx| {
                                    *c.active_settings_section.write().expect("sec") = sec;
                                    cx.refresh_windows();
                                });
                            if is_cur {
                                row = row
                                    .bg(argb_alpha(
                                        palette.primary,
                                        if palette.dark { 0.16 } else { 0.14 },
                                    ))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(argb_to_hsla(palette.on_background));
                            } else {
                                row = row
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .hover(|s| s.bg(argb_alpha(palette.on_background, 0.05)));
                            }
                            row.child(label)
                        })),
                ),
        )
        // Scrollable Section Content
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scrollbar()
                .child(
                    div()
                        .w_full()
                        .max_w(px(820.0))
                        .p(px(24.0))
                        .flex()
                        .flex_col()
                        .gap(px(16.0))
                        .when_some(status_banner.map(str::to_string), |el, msg| {
                            el.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .px(px(14.0))
                                    .py(px(10.0))
                                    .rounded(px(10.0))
                                    .border_1()
                                    .border_color(argb_alpha(palette.primary, 0.35))
                                    .bg(argb_to_hsla(palette.primary_container))
                                    .text_size(px(13.0))
                                    .text_color(argb_to_hsla(palette.on_primary_container))
                                    .child(msg),
                            )
                        })
                        .child(match active_section {
                            SettingsSection::General => {
                                render_general(ctrl, palette, inputs).into_any_element()
                            }
                            SettingsSection::Theme => {
                                render_theme(ctrl, palette, inputs).into_any_element()
                            }
                            SettingsSection::Services => {
                                render_services(ctrl, palette, inputs).into_any_element()
                            }
                            SettingsSection::Agent => {
                                render_agent(ctrl, palette, inputs).into_any_element()
                            }
                            SettingsSection::Voice => render_voice(ctrl, palette).into_any_element(),
                            SettingsSection::Tools => render_tools(ctrl, palette).into_any_element(),
                            SettingsSection::Integrations => {
                                render_integrations(ctrl, palette, inputs, cx_app)
                                    .into_any_element()
                            }
                            SettingsSection::Skills => {
                                render_skills(ctrl, palette).into_any_element()
                            }
                            SettingsSection::Developer => {
                                render_developer(ctrl, palette).into_any_element()
                            }
                        }),
                ),
        )
}

fn section_card(palette: &GestuPalette) -> gpui_kit::Div {
    div()
        .w_full()
        .min_w_0()
        .p(px(18.0))
        .rounded(px(14.0))
        .border_1()
        .border_color(hairline(palette))
        .bg(argb_to_hsla(palette.surface_container_low))
        .flex()
        .flex_col()
        .gap(px(12.0))
}

fn card_title(title: &str, subtitle: Option<&str>, palette: &GestuPalette) -> gpui_kit::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .child(
            div()
                .text_size(px(15.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(title.to_string()),
        )
        .when_some(subtitle.map(str::to_string), |el, sub| {
            el.child(
                div()
                    .text_size(px(12.5))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(sub),
            )
        })
}

fn chip_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let mut chip = div()
        .id(id.into())
        .cursor_pointer()
        .px(px(11.0))
        .py(px(6.0))
        .rounded(px(9.0))
        .border_1()
        .text_size(px(12.5))
        .on_click(move |_, win, cx| {
            on_click(win, cx);
        });

    if active {
        chip = chip
            .bg(argb_to_hsla(palette.primary_container))
            .border_color(argb_alpha(palette.primary, 0.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(argb_to_hsla(palette.on_primary_container));
    } else {
        chip = chip
            .bg(argb_to_hsla(palette.surface_container))
            .border_color(hairline(palette))
            .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
            .text_color(argb_to_hsla(palette.on_background));
    }

    chip.child(label.into())
}

fn action_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    danger: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let (bg, fg, border_c) = if danger {
        (
            argb_to_hsla(palette.error_container),
            argb_to_hsla(palette.on_error_container),
            argb_alpha(palette.error, 0.35),
        )
    } else if primary {
        (
            argb_to_hsla(palette.primary),
            argb_to_hsla(palette.on_primary),
            argb_to_hsla(palette.primary),
        )
    } else {
        (
            argb_to_hsla(palette.surface_container_high),
            argb_to_hsla(palette.on_background),
            hairline(palette),
        )
    };

    div()
        .id(id.into())
        .cursor_pointer()
        .px(px(13.0))
        .py(px(7.0))
        .rounded(px(9.0))
        .border_1()
        .border_color(border_c)
        .bg(bg)
        .hover(|s| s.opacity(0.9))
        .text_size(px(12.5))
        .font_weight(if primary {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(fg)
        .on_click(move |_, win, cx| {
            on_click(win, cx);
        })
        .child(label.into())
}

fn themed_input_box(palette: &GestuPalette, input: Input) -> gpui_kit::Div {
    div()
        .w_full()
        .min_w_0()
        .rounded(px(10.0))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(hairline(palette))
        .px(px(8.0))
        .py(px(2.0))
        .child(input.appearance(false).bordered(false))
}

fn themed_textarea_box(palette: &GestuPalette, area: Textarea) -> gpui_kit::Div {
    div()
        .w_full()
        .min_w_0()
        .rounded(px(10.0))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(hairline(palette))
        .p(px(8.0))
        .child(area.appearance(false).bordered(false))
}

fn field_label(text: &str, palette: &GestuPalette) -> gpui_kit::Div {
    div()
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(argb_to_hsla(palette.on_surface_variant))
        .child(text.to_string())
}

// ============================================================================
// 1. GENERAL (Shared Folders, Total Privacy, Chat Display, Full Access, Startup, Backup)
// ============================================================================

fn render_general(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let folders = ctrl.settings.shared_folders();
    let total_privacy = ctrl.settings.total_privacy_mode();
    let show_thinking = ctrl.settings.show_thinking_in_chat();
    let show_tools = ctrl.settings.show_tool_runs_in_chat();
    let show_stats = ctrl.settings.show_response_stats_in_chat();
    let dry_run = ctrl.settings.dry_run_mode();
    let full_access = ctrl.settings.is_full_access_mode();
    let autostart = ctrl.is_auto_start_enabled();
    let selected_backup = inputs.backup_sections.read().expect("backup sec").clone();
    let line = hairline(palette);

    let c_pick_folder = ctrl.clone();
    let c_manual_folder = ctrl.clone();
    let sf_input = inputs.shared_folder_path.clone();
    let c_priv = ctrl.clone();
    let c_think = ctrl.clone();
    let c_tools = ctrl.clone();
    let c_stats = ctrl.clone();
    let c_dry = ctrl.clone();
    let c_full = ctrl.clone();
    let c_auto = ctrl.clone();
    let c_exp = ctrl.clone();
    let c_imp = ctrl.clone();
    let sec_exp = inputs.backup_sections.clone();
    let sec_imp = inputs.backup_sections.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        // Shared Folders Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Shared Folders",
                    Some("Folders Gestu can inspect and edit. The Primary (Default) folder is used as your default workspace."),
                    palette,
                ))
                .when(folders.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("No shared folders added yet."),
                    )
                })
                .children(folders.into_iter().enumerate().map(|(i, f)| {
                    let is_primary = i == 0;
                    let path_promote = f.path.clone();
                    let path_ro = f.path.clone();
                    let read_only = f.read_only;
                    let c_prom = ctrl.clone();
                    let c_ro = ctrl.clone();
                    let c_rem = ctrl.clone();

                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .p(px(10.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(if is_primary {
                            argb_alpha(palette.primary, 0.45)
                        } else {
                            line
                        })
                        .bg(argb_to_hsla(palette.surface_container))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .when(is_primary, |e| {
                                    e.child(
                                        div()
                                            .flex_shrink_0()
                                            .px(px(6.0))
                                            .py(px(2.0))
                                            .rounded(px(6.0))
                                            .bg(argb_to_hsla(palette.primary_container))
                                            .text_size(px(10.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_primary_container))
                                            .child("Primary"),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_family("JetBrains Mono")
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(f.path),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .flex_shrink_0()
                                .when(!is_primary, |e| {
                                    e.child(action_pill(
                                        format!("sf-primary-{i}"),
                                        "Set Default",
                                        false,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            c_prom.settings.promote_shared_folder_primary(&path_promote);
                                            cx.refresh_windows();
                                        },
                                    ))
                                })
                                .child(chip_pill(
                                    format!("sf-ro-{i}"),
                                    if read_only { "Read-Only" } else { "Read/Write" },
                                    read_only,
                                    palette,
                                    move |_, cx| {
                                        let mut cur = c_ro.settings.shared_folders();
                                        if let Some(slot) = cur
                                            .iter_mut()
                                            .find(|item| item.path.eq_ignore_ascii_case(&path_ro))
                                        {
                                            slot.read_only = !slot.read_only;
                                            c_ro.settings.set_shared_folders(&cur);
                                        }
                                        cx.refresh_windows();
                                    },
                                ))
                                .child(action_pill(
                                    format!("sf-rem-{i}"),
                                    "Remove",
                                    false,
                                    true,
                                    palette,
                                    move |_, cx| {
                                        c_rem.remove_shared_folder(i);
                                        cx.refresh_windows();
                                    },
                                )),
                        )
                }))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(action_pill(
                            "pick-shared-folder-btn",
                            "Pick Folder...",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                let c = c_pick_folder.clone();
                                crate::dialogs::run(
                                    cx,
                                    || rfd::FileDialog::new().pick_folder(),
                                    move |folder, _| c.add_shared_folder(folder.display().to_string()),
                                );
                            },
                        ))
                        .child(div().flex_1().min_w(px(220.0)).child(themed_input_box(
                            palette,
                            Input::new(&inputs.shared_folder_path),
                        )))
                        .child(action_pill(
                            "add-manual-folder-btn",
                            "Add Path",
                            false,
                            false,
                            palette,
                            move |window, cx| {
                                let raw = sf_input.read(cx).value().to_string();
                                let cleaned = strip_explorer_quotes(&raw);
                                if !cleaned.is_empty() {
                                    c_manual_folder.add_shared_folder(cleaned);
                                    sf_input.update(cx, |s, c| s.set_value("", window, c));
                                    cx.refresh_windows();
                                }
                            },
                        )),
                ),
        )
        // Total Privacy & Chat Display Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Privacy & Chat Display",
                    Some("Total Privacy Mode hard-blocks all cloud LLM requests, web search/fetch, and remote HTTP MCP servers (local GGUF / loopback and stdio MCP stay enabled)."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(chip_pill(
                            "gen-total-privacy",
                            format!("Total Privacy Mode: {}", if total_privacy { "ON" } else { "OFF" }),
                            total_privacy,
                            palette,
                            move |_, cx| {
                                c_priv.toggle_total_privacy();
                                cx.refresh_windows();
                            },
                        ))
                        .child(chip_pill(
                            "gen-show-thinking",
                            format!("Show Thinking: {}", if show_thinking { "ON" } else { "OFF" }),
                            show_thinking,
                            palette,
                            move |_, cx| {
                                c_think.settings.set_show_thinking_in_chat(!show_thinking);
                                cx.refresh_windows();
                            },
                        ))
                        .child(chip_pill(
                            "gen-show-tools",
                            format!("Show Tool Runs: {}", if show_tools { "ON" } else { "OFF" }),
                            show_tools,
                            palette,
                            move |_, cx| {
                                c_tools.settings.set_show_tool_runs_in_chat(!show_tools);
                                cx.refresh_windows();
                            },
                        ))
                        .child(chip_pill(
                            "gen-show-stats",
                            format!("Show Response Stats: {}", if show_stats { "ON" } else { "OFF" }),
                            show_stats,
                            palette,
                            move |_, cx| {
                                c_stats.settings.set_show_response_stats_in_chat(!show_stats);
                                cx.refresh_windows();
                            },
                        ))
                        .child(chip_pill(
                            "gen-dry-run",
                            format!("Dry-Run Mode: {}", if dry_run { "ON" } else { "OFF" }),
                            dry_run,
                            palette,
                            move |_, cx| {
                                c_dry.toggle_dry_run();
                                cx.refresh_windows();
                            },
                        )),
                ),
        )
        // Full Access Mode Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Full Access Mode",
                    Some("Bypasses per-action confirmation prompts for file edits, shell commands, desktop automation, and background tasks."),
                    palette,
                ))
                .child(
                    div()
                        .w_full()
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(argb_alpha(palette.error, if full_access { 0.65 } else { 0.3 }))
                        .bg(if full_access {
                            argb_to_hsla(palette.error_container)
                        } else {
                            argb_alpha(palette.error_container, 0.3)
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(if full_access {
                                    argb_to_hsla(palette.on_error_container)
                                } else {
                                    argb_to_hsla(palette.on_background)
                                })
                                .child(if full_access {
                                    "CAUTION: Full Access Mode is ACTIVE. Destructive file, shell, and desktop tools execute without confirmation."
                                } else {
                                    "Recommended OFF for day-to-day work. Turn on only when you explicitly want autonomous execution."
                                }),
                        )
                        .child(action_pill(
                            "gen-full-access-toggle",
                            if full_access { "Disable Full Access" } else { "Enable Full Access" },
                            false,
                            !full_access,
                            palette,
                            move |_, cx| {
                                c_full.settings.set_full_access_mode(!full_access);
                                cx.refresh_windows();
                            },
                        )),
                ),
        )
        // System Startup & Selective Backup/Import Card
        .child(
            section_card(palette)
                .child(card_title(
                    "System & Selective Backup / Import",
                    Some("Configure Windows startup behavior and export or import selected encrypted settings sections as JSON."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(chip_pill(
                            "gen-autostart",
                            format!("Start with Windows: {}", if autostart { "ON" } else { "OFF" }),
                            autostart,
                            palette,
                            move |_, cx| {
                                let msg = match c_auto.toggle_auto_start(!autostart) {
                                    Ok(()) => "Updated Windows startup entry".into(),
                                    Err(e) => format!("Startup update failed: {e}"),
                                };
                                let _ = c_auto.ui_tx.send(UiNotification::StatusMessage(msg));
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(field_label("Sections to include in Export / Import:", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(ImportSection::ALL.iter().copied().map(|sec| {
                            let active = selected_backup.contains(&sec);
                            let slot = inputs.backup_sections.clone();
                            chip_pill(
                                format!("bk-sec-{sec:?}"),
                                sec.label(),
                                active,
                                palette,
                                move |_, cx| {
                                    let mut g = slot.write().expect("backup sec");
                                    if g.contains(&sec) {
                                        g.remove(&sec);
                                    } else {
                                        g.insert(sec);
                                    }
                                    drop(g);
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(action_pill(
                            "gen-export-json",
                            "Export Backup JSON...",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                let secs = sec_exp.read().expect("backup sec").clone();
                                if secs.is_empty() {
                                    let _ = c_exp.ui_tx.send(UiNotification::StatusMessage(
                                        "Select at least one section to export.".into(),
                                    ));
                                    return;
                                }
                                let c_exp = c_exp.clone();
                                crate::dialogs::run(cx, || rfd::FileDialog::new().set_file_name("gestu-backup.json").save_file(), move |path, cx| {
                                    let msg = match export_to_json(
                                        &c_exp.settings,
                                        Some(c_exp.conversations_db.as_ref()),
                                        &secs,
                                    )
                                    .map_err(|e| e.to_string())
                                    .and_then(|json| {
                                        serde_json::to_string_pretty(&json).map_err(|e| e.to_string())
                                    })
                                    .and_then(|pretty| {
                                        std::fs::write(&path, pretty).map_err(|e| e.to_string())
                                    }) {
                                        Ok(()) => format!("Exported {} section(s) to {}", secs.len(), path.display()),
                                        Err(e) => format!("Export failed: {e}"),
                                    };
                                    let _ = c_exp.ui_tx.send(UiNotification::StatusMessage(msg));
                                    cx.refresh_windows();
                                });
                            },
                        ))
                        .child(action_pill(
                            "gen-import-json",
                            "Import Backup JSON...",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                let secs = sec_imp.read().expect("backup sec").clone();
                                if secs.is_empty() {
                                    let _ = c_imp.ui_tx.send(UiNotification::StatusMessage(
                                        "Select at least one section to import.".into(),
                                    ));
                                    return;
                                }
                                let c_imp = c_imp.clone();
                                crate::dialogs::run(cx, || rfd::FileDialog::new().add_filter("JSON Backup", &["json"]).pick_file(), move |path, cx| {
                                    let msg = match std::fs::read_to_string(&path)
                                        .map_err(|e| e.to_string())
                                        .and_then(|raw| {
                                            serde_json::from_str::<serde_json::Value>(&raw)
                                                .map_err(|e| e.to_string())
                                        })
                                        .and_then(|val| {
                                            import_from_json(
                                                &c_imp.settings,
                                                Some(c_imp.conversations_db.as_ref()),
                                                &val,
                                                &secs,
                                            )
                                            .map_err(|e| e.to_string())
                                        }) {
                                        Ok(_) => {
                                            let _ = c_imp.ui_tx.send(UiNotification::ThemeChanged);
                                            format!("Imported {} section(s) from {}", secs.len(), path.display())
                                        }
                                        Err(e) => format!("Import failed: {e}"),
                                    };
                                    let _ = c_imp.ui_tx.send(UiNotification::StatusMessage(msg));
                                    cx.refresh_windows();
                                });
                            },
                        )),
                ),
        )
}

// ============================================================================
// 2. THEME & CANVAS
// ============================================================================

fn render_theme(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let cur_theme = ctrl.settings.theme_mode();
    let cur_canvas = ctrl.settings.canvas_background();
    let cur_scale = ctrl.settings.ui_scale();

    let c_canvas_hex = ctrl.clone();
    let canvas_in = inputs.custom_canvas_hex.clone();
    let c_custom = ctrl.clone();
    let p_in = inputs.custom_primary.clone();
    let s_in = inputs.custom_secondary.clone();
    let b_in = inputs.custom_bg.clone();

    let scale_presets: &[(f32, &str)] = &[
        (0.85, "85%"),
        (0.95, "95%"),
        (1.0, "100%"),
        (1.10, "110%"),
        (1.25, "125%"),
    ];

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        // Themes Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Themes (17)",
                    Some("Color palettes ported from Gestu across light, dark, OLED, and Nordic themes."),
                    palette,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(ThemeMode::ALL.iter().copied().map(|mode| {
                            let c_t = ctrl.clone();
                            let sample = palette_for(
                                mode,
                                CanvasBackground::ThemeDefault,
                                "",
                                &ctrl.settings.custom_theme_primary_hex(),
                                &ctrl.settings.custom_theme_secondary_hex(),
                                &ctrl.settings.custom_theme_background_hex(),
                                palette.dark,
                            );
                            let active = mode == cur_theme;
                            let mut pill = div()
                                .id(SharedString::from(format!("thm-{}", mode.as_name())))
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(9.0))
                                .border_1()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(7.0))
                                .text_size(px(12.5))
                                .on_click(move |_, _, cx| {
                                    c_t.settings.set_theme_mode(mode);
                                    let _ = c_t.ui_tx.send(UiNotification::ThemeChanged);
                                    cx.refresh_windows();
                                });
                            if active {
                                pill = pill
                                    .bg(argb_to_hsla(palette.primary_container))
                                    .border_color(argb_alpha(palette.primary, 0.55))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(argb_to_hsla(palette.on_primary_container));
                            } else {
                                pill = pill
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .border_color(hairline(palette))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .text_color(argb_to_hsla(palette.on_background));
                            }
                            pill.child(
                                div()
                                    .w(px(10.0))
                                    .h(px(10.0))
                                    .rounded(px(999.0))
                                    .bg(argb_to_hsla(sample.primary))
                                    .border_1()
                                    .border_color(argb_alpha(sample.on_background, 0.25)),
                            )
                            .child(
                                div()
                                    .w(px(8.0))
                                    .h(px(8.0))
                                    .rounded(px(999.0))
                                    .bg(argb_to_hsla(sample.background))
                                    .border_1()
                                    .border_color(argb_alpha(sample.on_background, 0.25)),
                            )
                            .child(mode.display_name())
                        })),
                ),
        )
        // UI Scale Card
        .child(
            section_card(palette)
                .child(card_title(
                    "UI Scale",
                    Some("Adjust text and interface density across chat, sidebar, and settings."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .children(scale_presets.iter().copied().map(|(scale, lbl)| {
                            let c_sc = ctrl.clone();
                            let active = (cur_scale - scale).abs() < 0.03;
                            chip_pill(
                                format!("ui-scale-{lbl}"),
                                lbl,
                                active,
                                palette,
                                move |_, cx| {
                                    c_sc.settings.set_ui_scale(scale);
                                    let _ = c_sc.ui_tx.send(UiNotification::ThemeChanged);
                                    cx.refresh_windows();
                                },
                            )
                        })),
                ),
        )
        // Canvas Background Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Canvas Background",
                    Some("Override the chat canvas with OLED Black, Deep Obsidian, Warm Parchment, or any custom hex color."),
                    palette,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(CanvasBackground::ALL.iter().copied().map(|bg| {
                            let c_b = ctrl.clone();
                            chip_pill(
                                format!("bg-{}", bg.as_name()),
                                bg.display_name(),
                                bg == cur_canvas,
                                palette,
                                move |_, cx| {
                                    c_b.settings.set_canvas_background(bg);
                                    let _ = c_b.ui_tx.send(UiNotification::ThemeChanged);
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().w(px(150.0)).child(themed_input_box(
                            palette,
                            Input::new(&inputs.custom_canvas_hex),
                        )))
                        .child(action_pill(
                            "apply-custom-canvas-hex",
                            "Apply Custom Canvas Hex",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                let hex = canvas_in.read(cx).value().trim().to_string();
                                if !hex.is_empty() {
                                    c_canvas_hex.settings.set_custom_canvas_hex(&hex);
                                    c_canvas_hex
                                        .settings
                                        .set_canvas_background(CanvasBackground::CustomColor);
                                    let _ = c_canvas_hex.ui_tx.send(UiNotification::ThemeChanged);
                                    cx.refresh_windows();
                                }
                            },
                        )),
                ),
        )
        // Custom Theme Colors Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Custom Theme Colors",
                    Some("Define custom Primary, Secondary, and Background hex values for the Custom theme."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .w(px(140.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(field_label("Primary Hex", palette))
                                .child(themed_input_box(
                                    palette,
                                    Input::new(&inputs.custom_primary),
                                )),
                        )
                        .child(
                            div()
                                .w(px(140.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(field_label("Secondary Hex", palette))
                                .child(themed_input_box(
                                    palette,
                                    Input::new(&inputs.custom_secondary),
                                )),
                        )
                        .child(
                            div()
                                .w(px(140.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(field_label("Background Hex", palette))
                                .child(themed_input_box(
                                    palette,
                                    Input::new(&inputs.custom_bg),
                                )),
                        )
                        .child(
                            div().pt(px(18.0)).child(action_pill(
                                "apply-custom-theme",
                                "Apply Custom Theme",
                                true,
                                false,
                                palette,
                                move |_, cx| {
                                    let p = p_in.read(cx).value().to_string();
                                    let s = s_in.read(cx).value().to_string();
                                    let b = b_in.read(cx).value().to_string();
                                    c_custom.settings.set_custom_theme_primary_hex(p.trim());
                                    c_custom.settings.set_custom_theme_secondary_hex(s.trim());
                                    c_custom.settings.set_custom_theme_background_hex(b.trim());
                                    c_custom.settings.set_theme_mode(ThemeMode::Custom);
                                    let _ = c_custom.ui_tx.send(UiNotification::ThemeChanged);
                                    cx.refresh_windows();
                                },
                            )),
                        ),
                ),
        )
}

// ============================================================================
// 3. SERVICES & LOCAL AI (Providers + Fallback Order + Local GGUF + Free/Pro)
// ============================================================================

fn render_services(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(render_providers_card(ctrl, palette, inputs))
        .child(render_local_gguf_card(ctrl, palette, inputs))
        .child(render_free_and_pro_card(ctrl, palette, inputs))
}

fn render_providers_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let instances = ctrl.settings.configured_service_instances();
    let cur_id = ctrl.settings.current_service_id();
    let active_inst = ctrl.active_service_instance();
    let all_defs = ctrl.all_provider_defs();
    let total_instances = instances.len();
    let line = hairline(palette);

    let ctrl_save = ctrl.clone();
    let k_ent = inputs.provider_api_key.clone();
    let m_ent = inputs.provider_model.clone();
    let b_ent = inputs.provider_base_url.clone();

    section_card(palette)
        .child(card_title(
            "Configured Providers & Fallback Order",
            Some("Gestu routes to the active provider first and falls back down enabled providers in order."),
            palette,
        ))
        .when(instances.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(12.5))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("No providers configured yet. Add a cloud provider or Local GGUF below."),
            )
        })
        .children(instances.into_iter().enumerate().map(|(idx, inst)| {
            let iid = inst.instance_id.clone();
            let sid = inst.service_id.clone();
            let is_active = iid == cur_id;
            let enabled = ctrl.settings.service_instance_enabled(&iid);
            let model_eff = ctrl.settings.instance_effective_model_id(&iid);
            let label = format!(
                "{}. {} ({})",
                idx + 1,
                service_by_id(&sid).display_name,
                if model_eff.is_empty() { iid.as_str() } else { model_eff.as_str() }
            );

            let c_sel = ctrl.clone();
            let iid_sel = iid.clone();
            let k_load = inputs.provider_api_key.clone();
            let m_load = inputs.provider_model.clone();
            let b_load = inputs.provider_base_url.clone();

            let c_en = ctrl.clone();
            let iid_en = iid.clone();
            let c_up = ctrl.clone();
            let iid_up = iid.clone();
            let c_dn = ctrl.clone();
            let iid_dn = iid.clone();

            div()
                .w_full()
                .min_w_0()
                .p(px(9.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(if is_active {
                    argb_alpha(palette.primary, 0.55)
                } else {
                    line
                })
                .bg(if is_active {
                    argb_alpha(palette.primary_container, 0.35)
                } else {
                    argb_to_hsla(palette.surface_container)
                })
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .id(SharedString::from(format!("inst-sel-{iid}")))
                        .flex_1()
                        .min_w_0()
                        .cursor_pointer()
                        .truncate()
                        .text_size(px(12.5))
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, window, cx| {
                            c_sel.settings.set_current_service_id(&iid_sel);
                            let key = c_sel.settings.instance_api_key(&iid_sel);
                            let model = c_sel.settings.instance_model_id(&iid_sel);
                            let base = c_sel.settings.instance_base_url(&iid_sel);
                            k_load.update(cx, |s, c| s.set_value(key, window, c));
                            m_load.update(cx, |s, c| s.set_value(model, window, c));
                            b_load.update(cx, |s, c| s.set_value(base, window, c));
                            cx.refresh_windows();
                        })
                        .child(label),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .flex_shrink_0()
                        .child(chip_pill(
                            format!("inst-en-{iid}"),
                            if enabled { "Enabled" } else { "Disabled" },
                            enabled,
                            palette,
                            move |_, cx| {
                                c_en.settings.set_service_instance_enabled(&iid_en, !enabled);
                                cx.refresh_windows();
                            },
                        ))
                        .when(idx > 0, |e| {
                            e.child(action_pill(
                                format!("inst-up-{iid}"),
                                "↑",
                                false,
                                false,
                                palette,
                                move |_, cx| {
                                    c_up.reorder_service_instance(&iid_up, -1);
                                    cx.refresh_windows();
                                },
                            ))
                        })
                        .when(idx + 1 < total_instances, |e| {
                            e.child(action_pill(
                                format!("inst-dn-{iid}"),
                                "↓",
                                false,
                                false,
                                palette,
                                move |_, cx| {
                                    c_dn.reorder_service_instance(&iid_dn, 1);
                                    cx.refresh_windows();
                                },
                            ))
                        }),
                )
        }))
        .when_some(active_inst, |el, inst| {
            let iid = inst.instance_id.clone();
            let sid = inst.service_id.clone();
            let iid_fetch = iid.clone();
            let sid_fetch = sid.clone();
            let iid_del = iid.clone();
            let c_fetch = ctrl.clone();
            let c_del = ctrl.clone();
            let cached_models = ctrl
                .fetched_models_cache
                .read()
                .expect("cache")
                .get(&iid)
                .cloned()
                .unwrap_or_default();
            let cur_thinking = ctrl.settings.instance_thinking_mode(&iid);

            el.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(14.0))
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(line)
                    .bg(argb_to_hsla(palette.surface_container_low))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.primary))
                            .child(format!(
                                "Editing: {} ({iid})",
                                service_by_id(&sid).display_name
                            )),
                    )
                    .child(themed_input_box(
                        palette,
                        Input::new(&inputs.provider_api_key).mask_toggle(),
                    ))
                    .child(themed_input_box(
                        palette,
                        Input::new(&inputs.provider_model),
                    ))
                    .child(themed_input_box(
                        palette,
                        Input::new(&inputs.provider_base_url),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .children(["", "low", "medium", "high", "xhigh", "none"].into_iter().map(
                                |wire| {
                                    let label = if wire.is_empty() { "Default" } else { wire };
                                    let is_sel = ThinkingDepth::from_wire(&cur_thinking)
                                        == ThinkingDepth::from_wire(wire);
                                    let c_th = ctrl.clone();
                                    let iid_th = iid.clone();
                                    chip_pill(
                                        format!("think-{label}"),
                                        format!("Think: {label}"),
                                        is_sel,
                                        palette,
                                        move |_, cx| {
                                            c_th.settings
                                                .set_instance_thinking_mode(&iid_th, wire);
                                            cx.refresh_windows();
                                        },
                                    )
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(action_pill(
                                "save-provider-btn",
                                "Save Credentials",
                                true,
                                false,
                                palette,
                                move |_, cx| {
                                    let key = k_ent.read(cx).value().to_string();
                                    let model = m_ent.read(cx).value().to_string();
                                    let base = b_ent.read(cx).value().to_string();
                                    ctrl_save.settings.set_instance_api_key(&iid, key.trim());
                                    ctrl_save.settings.set_instance_model_id(&iid, model.trim());
                                    ctrl_save.settings.set_instance_base_url(&iid, base.trim());
                                    let _ = ctrl_save.ui_tx.send(UiNotification::StatusMessage(
                                        "Saved provider configuration".into(),
                                    ));
                                    cx.refresh_windows();
                                },
                            ))
                            .child(action_pill(
                                "fetch-models-btn",
                                "Fetch Models",
                                false,
                                false,
                                palette,
                                move |_, _| {
                                    c_fetch.fetch_models_for_instance(
                                        iid_fetch.clone(),
                                        sid_fetch.clone(),
                                    );
                                },
                            ))
                            .child(action_pill(
                                "remove-provider-btn",
                                "Remove",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    c_del.remove_service_instance(&iid_del);
                                    cx.refresh_windows();
                                },
                            )),
                    )
                    .when(!cached_models.is_empty(), |inner| {
                        let m_pick = inputs.provider_model.clone();
                        let iid_pick = inst.instance_id.clone();
                        let c_pick = ctrl.clone();
                        inner.child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(5.0))
                                .children(cached_models.into_iter().take(18).map(|m| {
                                    let mid = m.id.clone();
                                    let mp = m_pick.clone();
                                    let cp = c_pick.clone();
                                    let ip = iid_pick.clone();
                                    chip_pill(
                                        format!("mdl-{}", m.id),
                                        m.id,
                                        false,
                                        palette,
                                        move |window, cx| {
                                            cp.settings.set_instance_model_id(&ip, &mid);
                                            mp.update(cx, |s, c| {
                                                s.set_value(mid.clone(), window, c)
                                            });
                                            cx.refresh_windows();
                                        },
                                    )
                                })),
                        )
                    }),
            )
        })
        .child(field_label(
            "Add Provider (includes Local GGUF / On-Device & Cloud):",
            palette,
        ))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(all_defs.into_iter().map(|def| {
                    let c_add = ctrl.clone();
                    let sid = def.id;
                    let k_add = inputs.provider_api_key.clone();
                    let m_add = inputs.provider_model.clone();
                    let b_add = inputs.provider_base_url.clone();
                    let chip_label = if def.is_on_device {
                        format!("+ {} (Local GGUF)", def.display_name)
                    } else {
                        format!("+ {}", def.display_name)
                    };
                    chip_pill(
                        format!("add-svc-{sid}"),
                        chip_label,
                        false,
                        palette,
                        move |window, cx| {
                            let new_inst = c_add.add_service_instance(sid);
                            let mid = c_add.settings.instance_model_id(&new_inst.instance_id);
                            k_add.update(cx, |s, c| s.set_value("", window, c));
                            m_add.update(cx, |s, c| s.set_value(mid, window, c));
                            b_add.update(cx, |s, c| s.set_value("", window, c));
                            cx.refresh_windows();
                        },
                    )
                })),
        )
}

fn render_local_gguf_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let status = ctrl.local_llama.status_snapshot();
    let models = ctrl.list_local_gguf_models();
    let cfg = ctrl.settings.local_engine_launch_config();
    let line = hairline(palette);

    let state_label = match status.state {
        LocalEngineState::Uninitialized => "Stopped",
        LocalEngineState::Initializing => "Starting",
        LocalEngineState::Ready => "Ready",
        LocalEngineState::Error => "Error",
    };
    let timing_suffix = status
        .last_timings
        .as_ref()
        .map(|t| format!(" · {:.1} tok/s", t.tokens_per_second))
        .unwrap_or_default();

    let c_import = ctrl.clone();
    let c_folder = ctrl.clone();
    let folders = ctrl.model_folders();
    let selected_path = ctrl.selected_local_model_path();
    let c_apply = ctrl.clone();
    let c_unload = ctrl.clone();
    let exe_in = inputs.local_server_exe.clone();
    let url_in = inputs.local_external_url.clone();

    let ctx_presets: &[(i32, &str)] = &[
        (0, "Auto"),
        (8192, "8k"),
        (16384, "16k"),
        (32768, "32k"),
        (49152, "49k"),
        (65536, "65k"),
    ];
    let gpu_presets: &[(i32, &str)] = &[(99, "All GPU (99)"), (24, "Balanced (24)"), (0, "CPU Only")];
    let kv_presets: &[(&str, &str)] = &[
        (LocalEngineLaunchConfig::KV_QUANT_F16, "f16 (Uncompressed)"),
        (LocalEngineLaunchConfig::KV_QUANT_Q8_0, "q8_0 (Balanced)"),
        (LocalEngineLaunchConfig::KV_QUANT_Q4_0, "q4_0 (Low VRAM)"),
    ];
    let idle_presets: &[(i32, &str)] = &[(0, "Never"), (5, "5 min"), (15, "15 min"), (30, "30 min"), (60, "60 min")];

    section_card(palette)
        .child(card_title(
            "Local GGUF Engine (llama-server)",
            Some("Run offline GGUF models on GPU or CPU with Flash Attention, KV-cache quantization, and idle auto-unload."),
            palette,
        ))
        // Status strip
        .child(
            div()
                .w_full()
                .p(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(format!(
                            "Status: {state_label} · Active model: {} · Context: {} tok{timing_suffix}",
                            status.active_model_id.as_deref().unwrap_or("None"),
                            status.context_window_tokens
                        )),
                )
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
                }),
        )
        // Discovered / Imported GGUF Models
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(field_label(
                    &format!("Local .gguf Models ({})", models.len()),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .child(action_pill(
                            "add-model-folder-btn",
                            "Add model folder...",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                let c_folder = c_folder.clone();
                                crate::dialogs::run(cx, || rfd::FileDialog::new().set_title("Choose a folder with .gguf models").pick_folder(), move |dir, _| {
                                    c_folder.add_model_folder(&dir);
                                });
                                cx.refresh_windows();
                            },
                        ))
                        .child(action_pill(
                    "import-gguf-btn",
                    "Copy .gguf in...",
                    false,
                    false,
                    palette,
                    move |_, cx| {
                        let c_import = c_import.clone();
                        crate::dialogs::run(cx, || rfd::FileDialog::new().add_filter("GGUF Models", &["gguf"]).pick_file(), move |path, cx| {
                            let msg = match c_import.import_local_gguf(&path) {
                                Ok(entry) => format!("Imported local model '{}'", entry.display_name),
                                Err(e) => format!("GGUF import failed: {e}"),
                            };
                            let _ = c_import.ui_tx.send(UiNotification::StatusMessage(msg));
                            cx.refresh_windows();
                        });
                    },
                )),
                ),
        )
        // Model folders: searched in place, three levels deep.
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Model folders:"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_family("JetBrains Mono")
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(r"%LOCALAPPDATA%\Gestu Data\models"),
                )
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
                    .text_size(px(12.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("No .gguf files found yet. Add a folder that holds them (for example E:\\Models) — models run in place, nothing is copied."),
            )
        })
        .children(models.into_iter().map(|m| {
            let is_sel = match (&selected_path, &m.file_path) {
                (Some(sel), Some(p)) => {
                    std::fs::canonicalize(sel).ok() == std::fs::canonicalize(p).ok()
                }
                _ => cfg.selected_local_model_id == m.id,
            };
            let path_sel = m.file_path.clone();
            let is_imported = m.is_imported;
            let mid_sel = m.id.clone();
            let mid_del = m.id.clone();
            let c_sel = ctrl.clone();
            let c_del = ctrl.clone();
            let quant = m.quantization.as_deref().unwrap_or("GGUF");
            let vision = if m.supports_vision { " · Vision" } else { "" };

            div()
                .w_full()
                .min_w_0()
                .p(px(9.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(if is_sel {
                    argb_alpha(palette.primary, 0.5)
                } else {
                    line
                })
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(m.display_name),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!(
                                    "{} · {quant} · {}{vision}",
                                    m.file_name,
                                    format_bytes(m.size_bytes)
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(chip_pill(
                            format!("gguf-sel-{}", m.id),
                            if is_sel { "Selected" } else { "Select" },
                            is_sel,
                            palette,
                            move |_, cx| {
                                // Selecting makes this file the model chat uses, and starts
                                // loading it.
                                match &path_sel {
                                    Some(p) => c_sel.select_local_model(p),
                                    None => c_sel.update_local_engine_config(|next| {
                                        next.selected_local_model_id = mid_sel.clone();
                                    }),
                                }
                                cx.refresh_windows();
                            },
                        ))
                        .when(is_imported, |row| row.child(action_pill(
                            format!("gguf-del-{}", m.id),
                            "Delete",
                            false,
                            true,
                            palette,
                            move |_, cx| {
                                let msg = match c_del.delete_local_gguf(&mid_del) {
                                    Ok(()) => format!("Deleted local model '{mid_del}'"),
                                    Err(e) => format!("Delete failed: {e}"),
                                };
                                let _ = c_del.ui_tx.send(UiNotification::StatusMessage(msg));
                                cx.refresh_windows();
                            },
                        ))),
                )
        }))
        // Launch Config Controls
        .child(field_label("Context Window Size:", palette))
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
                            c_ctx.settings.set_local_engine_launch_config(&next); c_ctx.reload_local_llama_config();
                            cx.refresh_windows();
                        },
                    )
                })),
        )
        .child(field_label("GPU Offload Layers & Flash Attention:", palette))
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
                            c_gpu.settings.set_local_engine_launch_config(&next); c_gpu.reload_local_llama_config();
                            cx.refresh_windows();
                        },
                    )
                }))
                .child({
                    let c_fa = ctrl.clone();
                    let fa = cfg.flash_attn;
                    chip_pill(
                        "gguf-flash-attn",
                        format!("Flash Attention: {}", if fa { "ON" } else { "OFF" }),
                        fa,
                        palette,
                        move |_, cx| {
                            let mut next = c_fa.settings.local_engine_launch_config();
                            next.flash_attn = !fa;
                            c_fa.settings.set_local_engine_launch_config(&next); c_fa.reload_local_llama_config();
                            cx.refresh_windows();
                        },
                    )
                }),
        )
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
                            c_kv.settings.set_local_engine_launch_config(&next); c_kv.reload_local_llama_config();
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
                            c_id.settings.set_local_engine_launch_config(&next); c_id.reload_local_llama_config();
                            cx.refresh_windows();
                        },
                    )
                })),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(field_label("Custom llama-server.exe Path (optional):", palette))
                .child(themed_input_box(
                    palette,
                    Input::new(&inputs.local_server_exe),
                ))
                .child(field_label("External Server URL (optional):", palette))
                .child(themed_input_box(
                    palette,
                    Input::new(&inputs.local_external_url),
                )),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(action_pill(
                    "gguf-apply-btn",
                    "Apply & Reload Config",
                    true,
                    false,
                    palette,
                    move |_, cx| {
                        let mut next = c_apply.settings.local_engine_launch_config();
                        next.server_exe_path = exe_in.read(cx).value().trim().to_string();
                        next.external_url = url_in.read(cx).value().trim().to_string();
                        c_apply.settings.set_local_engine_launch_config(&next); c_apply.reload_local_llama_config();
                        c_apply.reload_local_llama_config();
                        let _ = c_apply.ui_tx.send(UiNotification::StatusMessage(
                            "Applied local GGUF engine configuration".into(),
                        ));
                        cx.refresh_windows();
                    },
                ))
                .child(action_pill(
                    "gguf-unload-btn",
                    "Unload Model",
                    false,
                    true,
                    palette,
                    move |_, cx| {
                        c_unload.unload_local_llama();
                        let _ = c_unload.ui_tx.send(UiNotification::StatusMessage(
                            "Unloaded local GGUF model".into(),
                        ));
                        cx.refresh_windows();
                    },
                )),
        )
}

fn render_free_and_pro_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let ent = ctrl.pro_manager.entitlement();
    let quota = ctrl.pro_manager.quota();
    let now = Utc::now().timestamp_millis();
    let local_lic = ctrl.pro_manager.local_licence_state(now);
    let free_state = ctrl.free_cloud.state();
    let line = hairline(palette);

    let c_claim = ctrl.clone();
    let c_refresh = ctrl.clone();
    let c_release = ctrl.clone();
    let c_free = ctrl.clone();
    let k_input = inputs.pro_key.clone();

    section_card(palette)
        .child(card_title(
            "Free Managed Cloud & Gestu Pro Licence",
            Some("Gestu Free Cloud gives starter cloud tokens out of the box; redeem a Pro key to unlock higher quotas and managed routing."),
            palette,
        ))
        // Free Managed Cloud strip
        .child(
            div()
                .w_full()
                .p(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(format!(
                            "Free Managed Cloud: {:?} · Route active: {} · Quota: {} / {} tokens",
                            free_state.phase,
                            if free_state.can_route() { "Yes" } else { "No" },
                            free_state.quota.used_tokens,
                            free_state.quota.limit_tokens
                        )),
                )
                .child(action_pill(
                    "free-cloud-reconcile-btn",
                    "Sync Free Route",
                    false,
                    false,
                    palette,
                    move |_, cx| {
                        let is_pro = c_free
                            .pro_manager
                            .is_pro_features_unlocked(Utc::now().timestamp_millis());
                        c_free
                            .free_cloud
                            .reconcile_route(is_pro, Utc::now().timestamp_millis());
                        let _ = c_free.ui_tx.send(UiNotification::StatusMessage(
                            "Reconciled Free Managed Cloud route".into(),
                        ));
                        cx.refresh_windows();
                    },
                )),
        )
        // Pro status & activation
        .child(
            div()
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(format!(
                    "Gestu Pro: {} ({:?}) · Quota: {} / {} tokens · Offline key: {:?}",
                    if ent.allowed { "Active" } else { "Inactive" },
                    ent.plan,
                    quota.used_tokens,
                    quota.limit_tokens,
                    local_lic.status
                )),
        )
        .child(themed_input_box(palette, Input::new(&inputs.pro_key)))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(action_pill(
                    "pro-claim-btn",
                    "Activate / Claim Key",
                    true,
                    false,
                    palette,
                    move |_, cx| {
                        let code = k_input.read(cx).value().to_string();
                        let c2 = c_claim.clone();
                        c_claim.runtime.spawn(async move {
                            let msg = match c2
                                .pro_manager
                                .redeem(&code, Utc::now().timestamp_millis())
                                .await
                            {
                                Ok(ok) => ok,
                                Err(e) => e,
                            };
                            let _ = c2.ui_tx.send(UiNotification::StatusMessage(msg));
                            let _ = c2.ui_tx.send(UiNotification::Refresh);
                        });
                    },
                ))
                .child(action_pill(
                    "pro-refresh-btn",
                    "Refresh Seat",
                    false,
                    false,
                    palette,
                    move |_, _| {
                        let c2 = c_refresh.clone();
                        c_refresh.runtime.spawn(async move {
                            let res = c2
                                .pro_manager
                                .refresh(true, Utc::now().timestamp_millis())
                                .await;
                            let msg = match res {
                                Ok(()) => "Seat refreshed".into(),
                                Err(e) => format!("Refresh failed: {e}"),
                            };
                            let _ = c2.ui_tx.send(UiNotification::StatusMessage(msg));
                            let _ = c2.ui_tx.send(UiNotification::Refresh);
                        });
                    },
                ))
                .child(action_pill(
                    "pro-release-btn",
                    "Release Seat",
                    false,
                    true,
                    palette,
                    move |_, _| {
                        let c2 = c_release.clone();
                        c_release.runtime.spawn(async move {
                            c2.pro_manager.release_seat().await;
                            let _ = c2
                                .ui_tx
                                .send(UiNotification::StatusMessage("Released device seat".into()));
                            let _ = c2.ui_tx.send(UiNotification::Refresh);
                        });
                    },
                )),
        )
}

// ============================================================================
// 4. AGENT, SOUL & MEMORY (+ Heartbeat & Scheduled Tasks)
// ============================================================================

fn render_agent(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let memories = ctrl.memory_store.get_all_memories();
    let evicted = ctrl.memory_store.get_evicted_memories();
    let mem_enabled = ctrl.settings.is_memory_enabled();
    let daily_count = DailyMemoryLogStore::new(ctrl.settings.clone()).get_all().len();
    let consent_queue = MemoryConsentQueueStore::new(ctrl.settings.clone()).list();
    let hb = ctrl.heartbeat_store.config();
    let tasks = ctrl.task_store.list_tasks();
    let sched_enabled = ctrl.settings.is_scheduling_enabled();
    let line = hairline(palette);

    let c_save_soul = ctrl.clone();
    let c_reset_soul = ctrl.clone();
    let soul_save_in = inputs.soul_editor.clone();
    let soul_reset_in = inputs.soul_editor.clone();
    let c_mem_en = ctrl.clone();
    let c_sched = ctrl.clone();
    let c_hb_toggle = ctrl.clone();
    let hb_toggle_val = hb.clone();
    let c_hb_prompt = ctrl.clone();
    let hb_prompt_in = inputs.heartbeat_prompt.clone();

    let hb_start_dec = hb.clone();
    let hb_start_inc = hb.clone();
    let hb_end_dec = hb.clone();
    let hb_end_inc = hb.clone();
    let c_sd = ctrl.clone();
    let c_si = ctrl.clone();
    let c_ed = ctrl.clone();
    let c_ei = ctrl.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        // Soul Editor Card
        .child(
            section_card(palette)
                .child(card_title(
                    "System Soul & Persona",
                    Some("Core identity, tone, and behavioral rules injected into every chat turn."),
                    palette,
                ))
                .child(themed_textarea_box(
                    palette,
                    Textarea::new(&inputs.soul_editor),
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(action_pill(
                            "save-soul-btn",
                            "Save Soul",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                let val = soul_save_in.read(cx).value().to_string();
                                c_save_soul.settings.set_soul_text(&val);
                                let _ = c_save_soul
                                    .ui_tx
                                    .send(UiNotification::StatusMessage("Soul saved".into()));
                                cx.refresh_windows();
                            },
                        ))
                        .child(action_pill(
                            "reset-soul-btn",
                            "Reset Default",
                            false,
                            false,
                            palette,
                            move |window, cx| {
                                c_reset_soul.settings.set_soul_text(DEFAULT_SOUL);
                                soul_reset_in
                                    .update(cx, |s, c| s.set_value(DEFAULT_SOUL, window, c));
                                let _ = c_reset_soul.ui_tx.send(UiNotification::StatusMessage(
                                    "Reset Soul to default".into(),
                                ));
                                cx.refresh_windows();
                            },
                        )),
                ),
        )
        // Memory Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Persistent Memory & Daily Log",
                    Some("Structured long-term facts, daily memory logs, and pending memory consent proposals."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(chip_pill(
                            "toggle-memory-enabled",
                            format!("Memory & Consent Gate: {}", if mem_enabled { "ON" } else { "OFF" }),
                            mem_enabled,
                            palette,
                            move |_, cx| {
                                c_mem_en.settings.set_memory_enabled(!mem_enabled);
                                cx.refresh_windows();
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!(
                                    "Active: {} / 50 · Evicted: {} · Daily Log: {} entries · Pending Consent: {}",
                                    memories.len(),
                                    evicted.len(),
                                    daily_count,
                                    consent_queue.len()
                                )),
                        ),
                )
                .children(memories.into_iter().take(25).map(|m| {
                    let key = m.key.clone();
                    let c_del = ctrl.clone();
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .p(px(10.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!(
                                    "[{:?}] {}: {} (x{})",
                                    m.category, m.key, m.content, m.hit_count
                                )),
                        )
                        .child(action_pill(
                            format!("mem-del-{}", m.key),
                            "Delete",
                            false,
                            true,
                            palette,
                            move |_, cx| {
                                c_del.memory_store.forget(&key);
                                cx.refresh_windows();
                            },
                        ))
                })),
        )
        // Heartbeat & Scheduled Tasks Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Heartbeat & Scheduled Tasks",
                    Some("Proactive background check-ins persisted to the dedicated Heartbeat thread, plus user-scheduled tasks."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(chip_pill(
                            "toggle-hb-btn",
                            format!("Heartbeat: {}", if hb.enabled { "ON" } else { "OFF" }),
                            hb.enabled,
                            palette,
                            move |_, cx| {
                                let mut next = hb_toggle_val.clone();
                                next.enabled = !next.enabled;
                                c_hb_toggle.heartbeat_store.set_config(&next);
                                cx.refresh_windows();
                            },
                        ))
                        .child(chip_pill(
                            "toggle-sched-btn",
                            format!("Scheduled Tasks: {}", if sched_enabled { "ON" } else { "OFF" }),
                            sched_enabled,
                            palette,
                            move |_, cx| {
                                c_sched.settings.set_scheduling_enabled(!sched_enabled);
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(field_label("Heartbeat Interval (minutes):", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children([15_i32, 30, 60, 120].into_iter().map(|mins| {
                            let c_int = ctrl.clone();
                            let hb_cur = hb.clone();
                            chip_pill(
                                format!("hb-int-{mins}"),
                                format!("{mins} min"),
                                hb.interval_minutes == mins,
                                palette,
                                move |_, cx| {
                                    let mut next = hb_cur.clone();
                                    next.interval_minutes = mins;
                                    c_int.heartbeat_store.set_config(&next);
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.0))
                        .child(field_label(
                            &format!(
                                "Active Hours: {:02}:00 – {:02}:00",
                                hb.active_hours_start, hb.active_hours_end
                            ),
                            palette,
                        ))
                        .child(action_pill(
                            "hb-start-dec",
                            "Start -1h",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                let mut next = hb_start_dec.clone();
                                next.active_hours_start = (next.active_hours_start - 1).clamp(0, 23);
                                c_sd.heartbeat_store.set_config(&next);
                                cx.refresh_windows();
                            },
                        ))
                        .child(action_pill(
                            "hb-start-inc",
                            "Start +1h",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                let mut next = hb_start_inc.clone();
                                next.active_hours_start = (next.active_hours_start + 1).clamp(0, 23);
                                c_si.heartbeat_store.set_config(&next);
                                cx.refresh_windows();
                            },
                        ))
                        .child(action_pill(
                            "hb-end-dec",
                            "End -1h",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                let mut next = hb_end_dec.clone();
                                next.active_hours_end = (next.active_hours_end - 1).clamp(0, 23);
                                c_ed.heartbeat_store.set_config(&next);
                                cx.refresh_windows();
                            },
                        ))
                        .child(action_pill(
                            "hb-end-inc",
                            "End +1h",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                let mut next = hb_end_inc.clone();
                                next.active_hours_end = (next.active_hours_end + 1).clamp(0, 23);
                                c_ei.heartbeat_store.set_config(&next);
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(field_label("Heartbeat Prompt:", palette))
                .child(themed_textarea_box(
                    palette,
                    Textarea::new(&inputs.heartbeat_prompt),
                ))
                .child(
                    div().flex().flex_row().child(action_pill(
                        "save-hb-prompt-btn",
                        "Save Heartbeat Prompt",
                        true,
                        false,
                        palette,
                        move |_, cx| {
                            let prompt = hb_prompt_in.read(cx).value().to_string();
                            c_hb_prompt.heartbeat_store.set_prompt(&prompt);
                            let _ = c_hb_prompt.ui_tx.send(UiNotification::StatusMessage(
                                "Saved Heartbeat prompt".into(),
                            ));
                            cx.refresh_windows();
                        },
                    )),
                )
                .child(field_label(
                    &format!("Scheduled Tasks ({})", tasks.len()),
                    palette,
                ))
                .when(tasks.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("No scheduled tasks yet."),
                    )
                })
                .children(tasks.into_iter().take(25).map(|t| {
                    let tid = t.id.clone();
                    let c_del = ctrl.clone();
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .p(px(10.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!(
                                    "{} · {:?} {}",
                                    t.description,
                                    t.trigger,
                                    t.cron.unwrap_or_default()
                                )),
                        )
                        .child(action_pill(
                            format!("task-del-{}", t.id),
                            "Delete",
                            false,
                            true,
                            palette,
                            move |_, cx| {
                                c_del.task_store.remove_task(&tid);
                                cx.refresh_windows();
                            },
                        ))
                })),
        )
}

// ============================================================================
// 5. VOICE & AUDIO (Native Windows TTS + Dictation)
// ============================================================================

fn render_voice(ctrl: &Arc<AppController>, palette: &GestuPalette) -> gpui_kit::Div {
    let read_aloud = ctrl.settings.read_replies_aloud();
    let cur_voice = ctrl.settings.tts_voice();
    let cur_speed = ctrl.settings.tts_speed();
    let cur_pitch = ctrl.settings.tts_pitch();
    let voices = ctrl.list_tts_voices();
    let is_dictating = ctrl.is_dictating.load(Ordering::Relaxed);

    let c_aloud = ctrl.clone();
    let c_test = ctrl.clone();
    let c_stop = ctrl.clone();
    let c_dict = ctrl.clone();

    let speed_presets: &[(f32, &str)] = &[
        (0.6, "0.6x (-4)"),
        (0.8, "0.8x (-2)"),
        (1.0, "1.0x (0)"),
        (1.25, "1.25x (+2)"),
        (1.5, "1.5x (+3)"),
        (1.8, "1.8x (+4)"),
    ];
    let pitch_presets: &[(f32, &str)] = &[
        (0.75, "Low (0.75x)"),
        (0.9, "Warm (0.9x)"),
        (1.0, "Default (1.0x)"),
        (1.15, "Bright (1.15x)"),
        (1.3, "High (1.3x)"),
    ];

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            section_card(palette)
                .child(card_title(
                    "Windows Text-to-Speech (TTS)",
                    Some("Offline Windows speech synthesis. Audio is synthesized locally on your PC."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(chip_pill(
                            "voice-read-aloud",
                            format!("Read Replies Aloud: {}", if read_aloud { "ON" } else { "OFF" }),
                            read_aloud,
                            palette,
                            move |_, cx| {
                                c_aloud.settings.set_read_replies_aloud(!read_aloud);
                                cx.refresh_windows();
                            },
                        ))
                        .child(action_pill(
                            "voice-test-speak",
                            "Test Speak",
                            true,
                            false,
                            palette,
                            move |_, _| {
                                c_test.test_tts_speak("Hello from Gestu on Windows.");
                            },
                        ))
                        .child(action_pill(
                            "voice-stop-speak",
                            "Stop",
                            false,
                            true,
                            palette,
                            move |_, cx| {
                                c_stop.stop_speaking();
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(field_label("Installed Windows Voices:", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child({
                            let c_def = ctrl.clone();
                            chip_pill(
                                "voice-pick-default",
                                "System Default",
                                cur_voice.trim().is_empty(),
                                palette,
                                move |_, cx| {
                                    c_def.settings.set_tts_voice("");
                                    cx.refresh_windows();
                                },
                            )
                        })
                        .children(voices.into_iter().enumerate().map(|(i, v)| {
                            let active = cur_voice.eq_ignore_ascii_case(&v);
                            let c_v = ctrl.clone();
                            let v_set = v.clone();
                            chip_pill(
                                format!("voice-pick-{i}"),
                                v,
                                active,
                                palette,
                                move |_, cx| {
                                    c_v.settings.set_tts_voice(&v_set);
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(field_label("Speech Speed:", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(speed_presets.iter().copied().map(|(spd, lbl)| {
                            let c_sp = ctrl.clone();
                            chip_pill(
                                format!("voice-spd-{lbl}"),
                                lbl,
                                (cur_speed - spd).abs() < 0.08,
                                palette,
                                move |_, cx| {
                                    c_sp.settings.set_tts_speed(spd);
                                    cx.refresh_windows();
                                },
                            )
                        })),
                )
                .child(field_label("Speech Pitch:", palette))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(pitch_presets.iter().copied().map(|(pt, lbl)| {
                            let c_pt = ctrl.clone();
                            chip_pill(
                                format!("voice-pt-{lbl}"),
                                lbl,
                                (cur_pitch - pt).abs() < 0.06,
                                palette,
                                move |_, cx| {
                                    c_pt.settings.set_tts_pitch(pt);
                                    cx.refresh_windows();
                                },
                            )
                        })),
                ),
        )
        .child(
            section_card(palette)
                .child(card_title(
                    "Windows Dictation (STT)",
                    Some("Use the Mic button in the chat composer or toggle here to dictate prompts using native Windows Speech Recognition."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(action_pill(
                            "voice-toggle-dictation",
                            if is_dictating { "Stop Dictation" } else { "Test Dictation" },
                            !is_dictating,
                            is_dictating,
                            palette,
                            move |_, cx| {
                                c_dict.toggle_dictation();
                                cx.refresh_windows();
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(if is_dictating {
                                    "Listening via Windows microphone..."
                                } else {
                                    "Idle. Make sure Windows Speech Recognition / microphone permission is enabled."
                                }),
                        ),
                ),
        )
}

// ============================================================================
// 6. TOOLS & PERMISSIONS (Confirm, Elevation, Per-Tool Switches, Audit Ledger)
// ============================================================================

fn render_tools(ctrl: &Arc<AppController>, palette: &GestuPalette) -> gpui_kit::Div {
    let confirm_dest = ctrl.settings.confirm_destructive_actions();
    let root_enabled = ctrl.settings.is_root_access_enabled();
    let unattended_root = ctrl.settings.is_unattended_root_allowed();
    let is_admin = gestu_win::elevation::is_user_admin();
    let trust = ctrl.trust_ledger.entries();
    let tool_ids = ctrl.registry.builtin_ids();

    let mut grouped: BTreeMap<&'static str, Vec<&'static str>> = BTreeMap::new();
    for id in tool_ids {
        grouped.entry(categorize_tool(id)).or_default().push(id);
    }

    let c_dest = ctrl.clone();
    let c_root = ctrl.clone();
    let c_unatt = ctrl.clone();
    let c_elev = ctrl.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        // Safety & Elevation Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Safety Gates & Windows Administrator Elevation",
                    Some("Control confirmation prompts, host shell access, and Windows UAC elevation."),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(8.0))
                                .bg(if is_admin {
                                    argb_to_hsla(palette.primary_container)
                                } else {
                                    argb_to_hsla(palette.surface_container)
                                })
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_admin {
                                    argb_to_hsla(palette.on_primary_container)
                                } else {
                                    argb_to_hsla(palette.on_surface_variant)
                                })
                                .child(if is_admin {
                                    "Privilege: Running as Administrator"
                                } else {
                                    "Privilege: Standard User"
                                }),
                        )
                        .when(!is_admin, |el| {
                            el.child(action_pill(
                                "tools-relaunch-admin",
                                "Restart as Administrator",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    let msg = match std::env::current_exe()
                                        .map_err(|e| e.to_string())
                                        .and_then(|exe| {
                                            gestu_win::elevation::relaunch_elevated(&exe)
                                        }) {
                                        Ok(()) => "Requested Windows Administrator relaunch.".into(),
                                        Err(e) => format!("Elevation failed: {e}"),
                                    };
                                    let _ = c_elev.ui_tx.send(UiNotification::StatusMessage(msg));
                                    cx.refresh_windows();
                                },
                            ))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(8.0))
                        .child(chip_pill(
                            "tools-confirm-dest",
                            format!(
                                "Confirm Destructive Actions: {}",
                                if confirm_dest { "ON" } else { "OFF" }
                            ),
                            confirm_dest,
                            palette,
                            move |_, cx| {
                                c_dest.settings.set_confirm_destructive_actions(!confirm_dest);
                                cx.refresh_windows();
                            },
                        ))
                        .child(chip_pill(
                            "tools-root-access",
                            format!("Root / Host Shell: {}", if root_enabled { "ON" } else { "OFF" }),
                            root_enabled,
                            palette,
                            move |_, cx| {
                                c_root.settings.set_root_access_enabled(!root_enabled);
                                cx.refresh_windows();
                            },
                        ))
                        .child(chip_pill(
                            "tools-unattended-root",
                            format!(
                                "Unattended Root (Scheduler): {}",
                                if unattended_root { "ON" } else { "OFF" }
                            ),
                            unattended_root,
                            palette,
                            move |_, cx| {
                                c_unatt
                                    .settings
                                    .set_unattended_root_allowed(!unattended_root);
                                cx.refresh_windows();
                            },
                        )),
                ),
        )
        // Per-Tool Switches Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Per-Tool Enable / Disable",
                    Some("Toggle individual built-in tools exposed to the model."),
                    palette,
                ))
                .children(grouped.into_iter().map(|(category, ids)| {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(field_label(category, palette))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(6.0))
                                .children(ids.into_iter().map(|tool_id| {
                                    let enabled = ctrl.settings.is_tool_enabled(tool_id, true);
                                    let c_t = ctrl.clone();
                                    chip_pill(
                                        format!("tool-sw-{tool_id}"),
                                        tool_id,
                                        enabled,
                                        palette,
                                        move |_, cx| {
                                            c_t.settings.set_tool_enabled(tool_id, !enabled);
                                            cx.refresh_windows();
                                        },
                                    )
                                })),
                        )
                })),
        )
        // Recent Tool Audit Card
        .child(
            section_card(palette)
                .child(card_title(
                    &format!("Recent Tool Audit ({} events)", trust.len()),
                    None,
                    palette,
                ))
                .when(trust.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("No tool audit events recorded yet."),
                    )
                })
                .children(trust.into_iter().take(12).map(|t| {
                    div()
                        .w_full()
                        .min_w_0()
                        .text_size(px(11.5))
                        .font_family("JetBrains Mono")
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(format!("{} -> {} ({})", t.label, t.outcome, t.trigger))
                })),
        )
}

// ============================================================================
// 7. INTEGRATIONS (Email IMAP/SMTP + MCP HTTP & Stdio + Stderr Diagnostics)
// ============================================================================

fn render_integrations(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    cx_app: &App,
) -> gpui_kit::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(render_email_accounts_card(ctrl, palette, inputs, cx_app))
        .child(render_mcp_card(ctrl, palette, inputs))
}

fn render_email_accounts_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    cx_app: &App,
) -> gpui_kit::Div {
    let accounts = ctrl.email_store.list_redacted();
    let typed_email = inputs.email_address.read(cx_app).value().trim().to_string();
    let detected = detect_email_provider(&typed_email);
    let line = hairline(palette);

    let c_add = ctrl.clone();
    let em_in = inputs.email_address.clone();
    let pw_in = inputs.email_password.clone();

    section_card(palette)
        .child(card_title(
            "Email Accounts (IMAP / SMTP)",
            Some("Credentials are stored encrypted with Windows DPAPI. Major providers auto-detect IMAP/SMTP hosts."),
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
                .child(div().flex_1().min_w(px(220.0)).child(themed_input_box(
                    palette,
                    Input::new(&inputs.email_address),
                )))
                .child(div().flex_1().min_w(px(200.0)).child(themed_input_box(
                    palette,
                    Input::new(&inputs.email_password).mask_toggle(),
                )))
                .child(action_pill(
                    "email-add-btn",
                    "Add Account",
                    true,
                    false,
                    palette,
                    move |window, cx| {
                        let email = em_in.read(cx).value().trim().to_string();
                        let password = pw_in.read(cx).value().to_string();
                        if email.is_empty() || !email.contains('@') {
                            let _ = c_add.ui_tx.send(UiNotification::StatusMessage(
                                "Enter a valid email address.".into(),
                            ));
                            return;
                        }
                        let preset = detect_email_provider(&email);
                        let domain = email.split('@').nth(1).unwrap_or("localhost");
                        let cfg = match preset {
                            Some(p) => EmailAccountConfig {
                                id: uuid::Uuid::new_v4().to_string(),
                                label: p.provider_name.clone(),
                                email: email.clone(),
                                username: email.clone(),
                                password,
                                provider: p.provider_name,
                                imap_host: p.imap_host,
                                imap_port: p.imap_port,
                                imap_use_tls: p.imap_use_tls,
                                smtp_host: p.smtp_host,
                                smtp_port: p.smtp_port,
                                smtp_use_starttls: p.smtp_use_starttls,
                                is_default: c_add.email_store.list_redacted().is_empty(),
                            },
                            None => EmailAccountConfig {
                                id: uuid::Uuid::new_v4().to_string(),
                                label: domain.to_string(),
                                email: email.clone(),
                                username: email.clone(),
                                password,
                                provider: domain.to_string(),
                                imap_host: format!("imap.{domain}"),
                                imap_port: 993,
                                imap_use_tls: true,
                                smtp_host: format!("smtp.{domain}"),
                                smtp_port: 587,
                                smtp_use_starttls: true,
                                is_default: c_add.email_store.list_redacted().is_empty(),
                            },
                        };
                        c_add.email_store.upsert(cfg);
                        em_in.update(cx, |s, c| s.set_value("", window, c));
                        pw_in.update(cx, |s, c| s.set_value("", window, c));
                        let _ = c_add.ui_tx.send(UiNotification::StatusMessage(format!(
                            "Saved email account {email}"
                        )));
                        cx.refresh_windows();
                    },
                )),
        )
        .when_some(detected, |el, preset| {
            el.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(8.0))
                    .bg(argb_alpha(palette.primary_container, 0.5))
                    .text_size(px(11.5))
                    .text_color(argb_to_hsla(palette.on_primary_container))
                    .child(format!(
                        "Detected {}: IMAP {}:{} · SMTP {}:{} {}",
                        preset.provider_name,
                        preset.imap_host,
                        preset.imap_port,
                        preset.smtp_host,
                        preset.smtp_port,
                        if preset.note.is_empty() {
                            String::new()
                        } else {
                            format!("— {}", preset.note)
                        }
                    )),
            )
        })
        .when(accounts.is_empty(), |el| {
            el.child(
                div()
                    .text_size(px(12.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("No email accounts configured."),
            )
        })
        .children(accounts.into_iter().map(|acc| {
            let aid = acc.id.clone();
            let c_del = ctrl.clone();
            div()
                .w_full()
                .min_w_0()
                .p(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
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
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!(
                                    "{} ({}){}",
                                    acc.email,
                                    acc.provider,
                                    if acc.is_default { " · Default" } else { "" }
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!(
                                    "IMAP {}:{} · SMTP {}:{}",
                                    acc.imap_host, acc.imap_port, acc.smtp_host, acc.smtp_port
                                )),
                        ),
                )
                .child(action_pill(
                    format!("email-del-{}", acc.id),
                    "Delete",
                    false,
                    true,
                    palette,
                    move |_, cx| {
                        c_del.email_store.remove(&aid);
                        cx.refresh_windows();
                    },
                ))
        }))
}

fn render_mcp_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let servers = ctrl.settings.mcp_servers();
    let presets = ctrl.popular_mcp_list();
    let statuses = ctrl.mcp_statuses.read().expect("mcp status").clone();
    let is_stdio = *inputs.mcp_transport_stdio.read().expect("mcp tr");
    let stderr_map = ctrl.runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_millis(15),
            ctrl.mcp_manager.all_stderr_logs(),
        )
        .await
        .unwrap_or_default()
    });
    let line = hairline(palette);

    let tr_http = inputs.mcp_transport_stdio.clone();
    let tr_stdio = inputs.mcp_transport_stdio.clone();
    let c_add = ctrl.clone();
    let c_imp = ctrl.clone();
    let c_sync = ctrl.clone();
    let n_in = inputs.mcp_name.clone();
    let u_in = inputs.mcp_url.clone();
    let cmd_in = inputs.mcp_cmd.clone();
    let args_in = inputs.mcp_args.clone();
    let tr_add = inputs.mcp_transport_stdio.clone();

    section_card(palette)
        .child(card_title(
            "MCP Servers (HTTP + Stdio)",
            Some("Connect remote HTTP MCP servers or local Windows stdio MCP servers (stdout JSON-RPC + stderr diagnostics)."),
            palette,
        ))
        // Transport mode switcher
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(chip_pill(
                    "mcp-mode-http",
                    "HTTP Server",
                    !is_stdio,
                    palette,
                    move |_, cx| {
                        *tr_http.write().expect("mcp tr") = false;
                        cx.refresh_windows();
                    },
                ))
                .child(chip_pill(
                    "mcp-mode-stdio",
                    "Stdio Process",
                    is_stdio,
                    palette,
                    move |_, cx| {
                        *tr_stdio.write().expect("mcp tr") = true;
                        cx.refresh_windows();
                    },
                )),
        )
        // Add form
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(div().w(px(170.0)).child(themed_input_box(
                    palette,
                    Input::new(&inputs.mcp_name),
                )))
                .when(!is_stdio, |el| {
                    el.child(div().flex_1().min_w(px(220.0)).child(themed_input_box(
                        palette,
                        Input::new(&inputs.mcp_url),
                    )))
                })
                .when(is_stdio, |el| {
                    el.child(div().w(px(150.0)).child(themed_input_box(
                        palette,
                        Input::new(&inputs.mcp_cmd),
                    )))
                    .child(div().flex_1().min_w(px(180.0)).child(themed_input_box(
                        palette,
                        Input::new(&inputs.mcp_args),
                    )))
                })
                .child(action_pill(
                    "add-mcp-btn",
                    if is_stdio { "Add Stdio" } else { "Add HTTP" },
                    true,
                    false,
                    palette,
                    move |window, cx| {
                        let name = n_in.read(cx).value().trim().to_string();
                        let stdio = *tr_add.read().expect("mcp tr");
                        if name.is_empty() {
                            return;
                        }
                        if stdio {
                            let cmd = cmd_in.read(cx).value().trim().to_string();
                            let args = parse_stdio_args(&args_in.read(cx).value());
                            if !cmd.is_empty() {
                                c_add.add_mcp_server(
                                    McpServerConfig {
                                        id: uuid::Uuid::new_v4().to_string(),
                                        name,
                                        url: String::new(),
                                        headers: Default::default(),
                                        is_enabled: true,
                                        command: cmd,
                                        args,
                                        env: Default::default(),
                                        cwd: String::new(),
                                        transport_type: McpTransportType::Stdio,
                                        require_write_confirmation: true,
                                    },
                                    c_add.clone(),
                                );
                                n_in.update(cx, |s, c| s.set_value("", window, c));
                                cmd_in.update(cx, |s, c| s.set_value("", window, c));
                                args_in.update(cx, |s, c| s.set_value("", window, c));
                            }
                        } else {
                            let url = u_in.read(cx).value().trim().to_string();
                            if !url.is_empty() {
                                c_add.add_mcp_server(
                                    McpServerConfig {
                                        id: uuid::Uuid::new_v4().to_string(),
                                        name,
                                        url,
                                        headers: Default::default(),
                                        is_enabled: true,
                                        command: String::new(),
                                        args: Vec::new(),
                                        env: Default::default(),
                                        cwd: String::new(),
                                        transport_type: McpTransportType::Http,
                                        require_write_confirmation: true,
                                    },
                                    c_add.clone(),
                                );
                                n_in.update(cx, |s, c| s.set_value("", window, c));
                                u_in.update(cx, |s, c| s.set_value("", window, c));
                            }
                        }
                    },
                ))
                .child(action_pill(
                    "import-claude-btn",
                    "Import Claude Desktop",
                    false,
                    false,
                    palette,
                    move |_, cx| {
                        let n = c_imp.import_claude_mcp(c_imp.clone());
                        let _ = c_imp.ui_tx.send(UiNotification::StatusMessage(format!(
                            "Imported {n} MCP server(s) from Claude Desktop"
                        )));
                        cx.refresh_windows();
                    },
                ))
                .child(action_pill(
                    "sync-mcp-btn",
                    "Sync All",
                    false,
                    false,
                    palette,
                    move |_, _| {
                        c_sync.sync_mcp_servers();
                    },
                )),
        )
        // Configured MCP servers
        .children(servers.iter().map(|s| {
            let sid = s.id.clone();
            let sid_toggle = s.id.clone();
            let enabled = s.is_enabled;
            let tr_badge = if s.is_stdio() { "STDIO" } else { "HTTP" };
            let st_label = match statuses.get(&sid) {
                Some(McpServerStatus::Connected(n)) => format!("Connected ({n} tools)"),
                Some(McpServerStatus::Disconnected) => "Disconnected".to_string(),
                Some(McpServerStatus::Error(e)) => format!("Error: {e}"),
                None => "Pending".to_string(),
            };
            let c_en = ctrl.clone();
            let c_del = ctrl.clone();

            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .p(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child(format!("[{tr_badge}] {} · {st_label}", s.name)),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(s.display_target()),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(chip_pill(
                            format!("mcp-en-{}", s.id),
                            if enabled { "Enabled" } else { "Disabled" },
                            enabled,
                            palette,
                            move |_, cx| {
                                let mut all = c_en.settings.mcp_servers();
                                if let Some(slot) = all.iter_mut().find(|m| m.id == sid_toggle) {
                                    slot.is_enabled = !slot.is_enabled;
                                    c_en.settings.set_mcp_servers(&all);
                                    c_en.sync_mcp_servers();
                                }
                                cx.refresh_windows();
                            },
                        ))
                        .child(action_pill(
                            format!("rem-mcp-{}", s.id),
                            "Remove",
                            false,
                            true,
                            palette,
                            move |_, _| {
                                c_del.remove_mcp_server(&sid, c_del.clone());
                            },
                        )),
                )
        }))
        // Presets
        .child(field_label("One-Click Popular Presets:", palette))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(presets.into_iter().map(|p| {
                    let c_p = ctrl.clone();
                    let name = p.name;
                    chip_pill(
                        format!("preset-{name}"),
                        format!("+ {name}"),
                        false,
                        palette,
                        move |_, _| {
                            c_p.add_mcp_server(p.to_config(None), c_p.clone());
                        },
                    )
                })),
        )
        // MCP Stderr Diagnostics
        .child(field_label("MCP Stderr Diagnostics:", palette))
        .child(
            div()
                .w_full()
                .max_h(px(160.0))
                .overflow_y_scrollbar()
                .p(px(10.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.background))
                .font_family("JetBrains Mono")
                .text_size(px(11.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .when(
                    stderr_map.values().all(Vec::is_empty),
                    |el| {
                        el.child(
                            div()
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("No stdio MCP stderr output captured."),
                        )
                    },
                )
                .children(stderr_map.into_iter().flat_map(|(sid, lines)| {
                    let server_name = servers
                        .iter()
                        .find(|s| s.id == sid)
                        .map(|s| s.name.clone())
                        .unwrap_or(sid);
                    lines.into_iter().rev().take(20).rev().map(move |l| {
                        div()
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(format!("[{server_name}] {l}"))
                    })
                })),
        )
}

// ============================================================================
// 8. SKILLS
// ============================================================================

fn render_skills(ctrl: &Arc<AppController>, palette: &GestuPalette) -> gpui_kit::Div {
    let skills = ctrl.skills.list_skills();
    let line = hairline(palette);
    let c_install = ctrl.clone();

    section_card(palette)
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(card_title(
                    &format!("Skills ({})", skills.len()),
                    Some("Reusable SKILL.md workflows triggered via /skill-id or matching phrases in chat."),
                    palette,
                ))
                .child(action_pill(
                    "skills-install-btn",
                    "Install SKILL.md...",
                    true,
                    false,
                    palette,
                    move |_, cx| {
                        let c_install = c_install.clone();
                        crate::dialogs::run(cx, || rfd::FileDialog::new().add_filter("Skill Markdown", &["md"]).pick_file(), move |path, cx| {
                            let msg = match std::fs::read_to_string(&path)
                                .map_err(|e| e.to_string())
                                .and_then(|raw| c_install.skills.install_skill(&raw))
                            {
                                Ok(sk) => format!("Installed skill '/{}'", sk.id),
                                Err(e) => format!("Skill install failed: {e}"),
                            };
                            let _ = c_install.ui_tx.send(UiNotification::StatusMessage(msg));
                            cx.refresh_windows();
                        });
                    },
                )),
        )
        .children(skills.into_iter().map(|sk| {
            let sid_en = sk.id.clone();
            let sid_del = sk.id.clone();
            let enabled = sk.enabled;
            let can_delete = sk.source == SkillSource::LocalData;
            let source_lbl = match sk.source {
                SkillSource::Bundled => "Bundled",
                SkillSource::LocalData => "Local",
                SkillSource::Workspace => "Workspace",
            };
            let c_en = ctrl.clone();
            let c_del = ctrl.clone();

            div()
                .w_full()
                .min_w_0()
                .p(px(11.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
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
                        .gap(px(3.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(format!("{} (/{})", sk.display_name, sk.id)),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(5.0))
                                        .bg(argb_to_hsla(palette.surface_container_high))
                                        .text_size(px(10.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(source_lbl),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(sk.description),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .flex_shrink_0()
                        .child(chip_pill(
                            format!("sk-en-{}", sk.id),
                            if enabled { "Enabled" } else { "Disabled" },
                            enabled,
                            palette,
                            move |_, cx| {
                                c_en.skills.set_enabled(&sid_en, !enabled);
                                cx.refresh_windows();
                            },
                        ))
                        .when(can_delete, |el| {
                            el.child(action_pill(
                                format!("sk-del-{}", sk.id),
                                "Delete",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    let _ = c_del.skills.delete_skill(&sid_del);
                                    cx.refresh_windows();
                                },
                            ))
                        }),
                )
        }))
}

// ============================================================================
// 9. DEVELOPER & DIAGNOSTICS (Usage Telemetry, Diagnostics Log Viewer, Onboarding)
// ============================================================================

fn render_developer(ctrl: &Arc<AppController>, palette: &GestuPalette) -> gpui_kit::Div {
    let (reply_count, total_in, total_out, est_cost) = ctrl.usage_stats_summary();
    let logs = ctrl.diagnostics.snapshot();
    let line = hairline(palette);

    let c_clear = ctrl.clone();
    let c_export = ctrl.clone();
    let c_onboard = ctrl.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        // Usage & Cost Telemetry Card
        .child(
            section_card(palette)
                .child(card_title(
                    "Usage & Cost Telemetry",
                    Some("Aggregated across persisted conversations using Gestu's built-in model pricing catalog."),
                    palette,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(10.0))
                        .child(dev_stat_tile("Assistant Replies", &reply_count.to_string(), palette))
                        .child(dev_stat_tile("Input Tokens", &total_in.to_string(), palette))
                        .child(dev_stat_tile("Output Tokens", &total_out.to_string(), palette))
                        .child(dev_stat_tile("Estimated Cost", &format_cost_usd(est_cost), palette)),
                ),
        )
        // Diagnostics Log Viewer Card
        .child(
            section_card(palette)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(card_title(
                            &format!("Diagnostics Log Viewer ({} entries)", logs.len()),
                            Some("Live bounded tracing log buffer covering app events, local LLM, scheduler, and MCP."),
                            palette,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(action_pill(
                                    "dev-export-logs",
                                    "Export .txt...",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        let c_export = c_export.clone();
                                        crate::dialogs::run(cx, || rfd::FileDialog::new().set_file_name("gestu-diagnostics.txt").save_file(), move |path, cx| {
                                            let text = c_export.diagnostics.export_text();
                                            let msg = match std::fs::write(&path, text) {
                                                Ok(()) => format!("Exported diagnostics to {}", path.display()),
                                                Err(e) => format!("Export failed: {e}"),
                                            };
                                            let _ = c_export
                                                .ui_tx
                                                .send(UiNotification::StatusMessage(msg));
                                            cx.refresh_windows();
                                        });
                                    },
                                ))
                                .child(action_pill(
                                    "dev-clear-logs",
                                    "Clear",
                                    false,
                                    true,
                                    palette,
                                    move |_, cx| {
                                        c_clear.diagnostics.clear();
                                        cx.refresh_windows();
                                    },
                                )),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(260.0))
                        .overflow_y_scrollbar()
                        .p(px(10.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.background))
                        .font_family("JetBrains Mono")
                        .text_size(px(11.0))
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .when(logs.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("No diagnostic log entries recorded yet."),
                            )
                        })
                        .children(logs.into_iter().rev().take(200).rev().map(|entry| {
                            let color = if entry.level.eq_ignore_ascii_case("ERROR") {
                                argb_to_hsla(palette.error)
                            } else if entry.level.eq_ignore_ascii_case("WARN") {
                                argb_to_hsla(palette.secondary)
                            } else {
                                argb_to_hsla(palette.on_background)
                            };
                            div()
                                .text_color(color)
                                .child(format!(
                                    "[{}] {:5} {}: {}",
                                    entry.timestamp_iso, entry.level, entry.target, entry.message
                                ))
                        })),
                ),
        )
        // Onboarding Replay Card
        .child(
            section_card(palette)
                .child(card_title(
                    "FirstNight Onboarding",
                    Some("Re-open the 5-step FirstNight setup wizard to review privacy, voice, and local/cloud model choices."),
                    palette,
                ))
                .child(
                    div().flex().flex_row().child(action_pill(
                        "dev-replay-onboarding",
                        "Replay FirstNight Setup",
                        true,
                        false,
                        palette,
                        move |_, cx| {
                            let _ = c_onboard.ui_tx.send(UiNotification::ShowOnboarding);
                            cx.refresh_windows();
                        },
                    )),
                ),
        )
}

fn dev_stat_tile(label: &str, value: &str, palette: &GestuPalette) -> gpui_kit::Div {
    div()
        .flex_1()
        .min_w(px(140.0))
        .p(px(12.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(hairline(palette))
        .bg(argb_to_hsla(palette.surface_container))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(value.to_string()),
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
            SettingsSection::Services,
            "Services & Local AI",
            "gguf"
        ));
        assert!(section_matches_query(
            SettingsSection::Services,
            "Services & Local AI",
            "llama"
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
            "diagnostics"
        ));
        assert!(!section_matches_query(
            SettingsSection::Voice,
            "Voice & Audio",
            "imap"
        ));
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
