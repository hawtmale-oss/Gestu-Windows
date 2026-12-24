//! Settings Sections: Tools & Permissions, Integrations (Email + MCP + Claude Desktop Import),
//! Skills, and Developer & Diagnostics (Telemetry -> Stats route, Windows updater, Logs).

use crate::turn_runtime::{read_recover, write_recover};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gestu_llm::pricing::format_cost_usd;
use gestu_storage::email::{EmailAccountConfig, detect_email_provider};
use gestu_storage::models::{McpServerConfig, McpTransportType};
use gestu_tools::mcp::manager::McpServerStatus;
use gestu_tools::mcp::presets::parse_claude_config_json;
use gestu_tools::skills::SkillSource;
use gestu_win::updater::{UpdateCheckError, UpdateCheckResult, check_for_update};
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    App, Div, FontWeight, InteractiveElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::icons::IconName;
use crate::state::{AppController, AppRoute, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{GestuRadius, page_header, pill_switch};

use super::components::{
    BadgeTone, action_pill_icon, card_header, chip_pill, field_label, open_external_url,
    settings_card_with, status_badge, themed_input_box, toggle_row, toggle_row_compact,
};
use super::rail::section_meta;
use super::search::card_ids;
use super::{SettingsInputs, categorize_tool, parse_stdio_args};

fn relay_controls(ctrl: &Arc<AppController>, palette: &GestuPalette, device: String) -> Div {
    use crate::relay_client::{polling, start_relay_poller};
    let layout = div().flex().flex_col().w_full().mt(px(10.)).gap(px(8.));
    if ctrl.settings.total_privacy_mode() {
        return layout.child(
            div()
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child("Total Privacy pauses relay checks."),
        );
    }
    let responsive = polling::responsive(&ctrl.settings, &device);
    let check = ctrl.clone();
    let change = ctrl.clone();
    let cadence = match ctrl.relay_control.seconds() {
        0 => "Checking relay…".to_string(),
        2 => "Checking every 2 seconds".to_string(),
        15 => "Checking every 15 seconds".to_string(),
        300 => "Checking every 5 minutes".to_string(),
        1800 => "Checking every 30 minutes".to_string(),
        n => format!("Retry in about {n} seconds"),
    };
    layout.child(toggle_row("relay-responsive", Some(IconName::RefreshCw),
        "Keep relay responsive",
        if responsive {"Check every 2 seconds even when idle. This uses more data."}
        else {"Adaptive checks save data. A phone request or bot job can wait up to 30 minutes when idle."},
        responsive,palette,move|_,cx|{
            if polling::set_responsive(&change.settings,&device,!responsive){
                start_relay_poller(&change);
            }else{
                let _=change.ui_tx.send(UiNotification::StatusMessage("Could not update relay checks. Check the paired phone and try again.".into()));
            }
            cx.refresh_windows();
        }))
    .child(div().flex().flex_row().items_center().gap(px(10.))
        .child(action_pill_icon("relay-check-now",Some(IconName::RefreshCw),"Check now",false,false,palette,move|_,cx|{
            if !check.settings.total_privacy_mode() && check.settings.relay_pairing().is_some(){
                start_relay_poller(&check);
                let _=check.ui_tx.send(UiNotification::StatusMessage("Relay check requested.".into()));
            }
            cx.refresh_windows();
        }))
        .child(div().text_size(px(12.5)).text_color(argb_to_hsla(palette.on_surface_variant)).child(cadence)))
}

/// Async state for the Gestu website App Updates card.
#[derive(Debug, Clone, Default)]
pub enum UpdateUiState {
    #[default]
    Idle,
    Checking,
    Checked(UpdateCheckResult),
    Error(String),
    /// S15: percent 0..100, or 255 when total size is unknown.
    Downloading(u8, Arc<tokio::sync::Notify>),
    Downloaded(UpdateCheckResult, std::path::PathBuf),
    DownloadFailed(UpdateCheckResult, String),
    Installing,
    Installed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UpdateAction {
    Download,
    Cancel,
    Install,
    Retry,
}

impl UpdateUiState {
    fn busy(&self) -> bool {
        matches!(
            self,
            Self::Checking | Self::Downloading(..) | Self::Installing
        )
    }

    fn action(&self) -> Option<UpdateAction> {
        match self {
            Self::Checked(info) | Self::DownloadFailed(info, _)
                if info.update_available
                    && info.msi_asset_url.is_some()
                    && info.msi_sha256.is_some() =>
            {
                Some(if matches!(self, Self::Checked(_)) {
                    UpdateAction::Download
                } else {
                    UpdateAction::Retry
                })
            }
            Self::Downloading(..) => Some(UpdateAction::Cancel),
            Self::Downloaded(..) => Some(UpdateAction::Install),
            _ => None,
        }
    }
}

fn run_update_action(
    ctrl: &Arc<AppController>,
    slot: &Arc<std::sync::RwLock<UpdateUiState>>,
    action: UpdateAction,
) {
    use gestu_win::updater::{download_msi, install_verified_msi};
    // Ignore stale button events and prevent simultaneous transfers or installs.
    let mut state = write_recover(slot);
    if state.action() != Some(action) {
        return;
    }
    let bg = ctrl.clone();
    let output = slot.clone();
    match state.clone() {
        UpdateUiState::Downloading(_, cancel) => cancel.notify_one(),
        UpdateUiState::Downloaded(info, path) => {
            *state = UpdateUiState::Installing;
            ctrl.runtime.spawn_blocking(move || {
                let next = match install_verified_msi(&info, &path) {
                    Ok(()) => UpdateUiState::Installed,
                    Err(e) => UpdateUiState::DownloadFailed(info, e),
                };
                *write_recover(&output) = next;
                let _ = bg.ui_tx.send(UiNotification::Refresh);
            });
        }
        UpdateUiState::Checked(info) | UpdateUiState::DownloadFailed(info, _) => {
            if ctrl.settings.total_privacy_mode() {
                *state = UpdateUiState::Error(UpdateCheckError::PrivacyModeBlocked.to_string());
                return;
            }
            let Some(url) = info.msi_asset_url.clone() else {
                return;
            };
            let dest = ctrl
                .data_dir
                .join("updates")
                .join(format!("Gestu-{}.msi", info.latest));
            let cancel = Arc::new(tokio::sync::Notify::new());
            *state = UpdateUiState::Downloading(0, cancel.clone());
            ctrl.runtime.spawn(async move {
                let progress = |done: u64, total: Option<u64>| {
                    let pct = match total {
                        Some(t) if t > 0 => (done.saturating_mul(100) / t).min(100) as u8,
                        _ => 255,
                    };
                    if let UpdateUiState::Downloading(last, _) = &mut *write_recover(&output)
                        && *last != pct
                    {
                        *last = pct;
                        let _ = bg.ui_tx.send(UiNotification::Refresh);
                    }
                };
                let result = tokio::select! {
                    biased;
                    _ = cancel.notified() => None,
                    result = download_msi(&url, &dest, info.msi_sha256.as_deref(), &progress) => Some(result),
                };
                *write_recover(&output) = match result {
                    None => UpdateUiState::Checked(info),
                    Some(Ok(())) => UpdateUiState::Downloaded(info, dest),
                    Some(Err(e)) => UpdateUiState::DownloadFailed(info, e.to_string()),
                };
                let _ = bg.ui_tx.send(UiNotification::Refresh);
            });
        }
        _ => {}
    }
}

// ============================================================================
// 6. TOOLS & PERMISSIONS (Windows Admin Elevation, Safety Gates, Per-Tool Switches, Audit)
// ============================================================================

pub(super) fn tool_title(id: &str) -> String {
    match id {
        "execute_shell_command" => "Run a PowerShell command".into(),
        "bg_start" => "Start a background command".into(),
        "bg_stop" => "Stop a background command".into(),
        "subagent" => "Delegate work to an agent".into(),
        "fs_mkdir" => "Create a folder".into(),
        "fs_delete" => "Delete a file or folder".into(),
        "desktop_list_apps" => "List installed apps".into(),
        "desktop_screenshot" => "Capture the screen".into(),
        "open_url" => "Open a link".into(),
        _ => {
            let mut title = id.trim_start_matches("fs_").replace('_', " ");
            if id.starts_with("fs_") {
                title.push_str(" · Files");
            }
            if let Some(first) = title.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            title
        }
    }
}

fn tool_scope(effect: Option<gestu_tools::registry::ToolEffect>, id: &str) -> &'static str {
    use gestu_tools::registry::ToolEffect;
    match id {
        "execute_shell_command" | "bg_start" => "Can change this PC",
        "send_email" => "Sends to recipients",
        "reply_email" => "Sends an approved reply · needs Send email",
        "move_email" => "Move one message · needs Delete email",
        "mark_email_read" => "Change read status · needs Read email",
        "fs_copy" => "Copy a file · needs file read and write access",
        "fs_stat" => "Inspect file details · needs file listing",
        "search_contacts" | "search_calendar_events" => "Gestu on this PC only · enable first",
        "create_contact" | "delete_contact" | "create_calendar_event" | "delete_calendar_event" => {
            "Requires local search and approval each time"
        }
        "fs_delete" => "Can permanently delete data",
        "delete_email" => "Moves one approved message to Trash",
        "desktop_screenshot" => "Can see private content",
        _ => match effect {
            Some(ToolEffect::ReadOnly) => "Read access",
            Some(ToolEffect::LocalState) => "Changes local data",
            Some(ToolEffect::World) => "Can take actions",
            None => "Check permissions",
        },
    }
}

pub fn render_tools(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::Tools);
    let confirm_dest = ctrl.settings.confirm_destructive_actions();
    let root_enabled = ctrl.settings.is_root_access_enabled();
    let unattended_root = ctrl.settings.is_unattended_root_allowed();
    let shell_state = if ctrl.settings.unattended_shell_enabled() {
        "Allowed until disabled"
    } else {
        "Blocked"
    };
    let workspace = ctrl.registry.context.workspace_dir.display().to_string();
    let expiry = ctrl.settings.root_always_allowed_until();
    let elevation = chrono::DateTime::from_timestamp_millis(expiry)
        .filter(|t| *t > chrono::Utc::now())
        .map(|t| {
            format!(
                "Interactive grant expires {}",
                t.with_timezone(&chrono::Local).format("%b %d %H:%M")
            )
        })
        .unwrap_or_else(|| "No active timed grant".to_string());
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
        .child(page_header(meta.label, meta.page_subtitle, palette))
        // Windows Administrator & Safety Gates Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::TOOLS_ADMIN),
            |card| {
                card.child(card_header(
                    IconName::Shield,
                    "Windows Administrator & Safety Gates",
                    Some("Elevation, confirmations & shell gates · Emergency stop: Ctrl+Alt+Backspace / Ctrl+Alt+Pause"),
                    palette,
                ))
                .child(
                    div()
                        .w_full()
                        .p(px(12.0))
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .border_color(hairline(palette))
                        .bg(argb_to_hsla(palette.surface_container))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(status_badge(
                                    if is_admin {
                                        "Running as Administrator"
                                    } else {
                                        "Standard User Privilege"
                                    },
                                    Some(if is_admin {
                                        IconName::ShieldCheck
                                    } else {
                                        IconName::Shield
                                    }),
                                    if is_admin {
                                        BadgeTone::Ok
                                    } else {
                                        BadgeTone::Neutral
                                    },
                                    palette,
                                ))
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(if is_admin {
                                            "Elevated UAC token active for system-wide Windows operations."
                                        } else {
                                            "Relaunch elevated only when needed for system administration."
                                        }),
                                ),
                        )
                        .when(!is_admin, |el| {
                            el.child(action_pill_icon(
                                "tools-relaunch-admin",
                                Some(IconName::ShieldAlert),
                                "Restart as Administrator",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    match std::env::current_exe()
                                        .map_err(|e| e.to_string())
                                        .and_then(|exe| {
                                            gestu_win::elevation::relaunch_elevated(&exe)
                                        }) {
                                        Ok(()) => {
                                            c_elev.shutdown();
                                            c_elev.release_single_instance_for_handover();
                                            cx.quit();
                                        }
                                        Err(e) => {
                                            let _ = c_elev.ui_tx.send(
                                                UiNotification::StatusMessage(format!(
                                                    "Elevation failed: {e}"
                                                )),
                                            );
                                            cx.refresh_windows();
                                        }
                                    }
                                },
                            ))
                        }),
                )
                .child(toggle_row(
                    "tools-confirm-dest",
                    Some(IconName::ShieldCheck),
                    "Confirm Destructive Actions",
                    if ctrl.is_full_access_effective() {
                        "Full Access can bypass confirmation. Mandatory checks and separate tool permissions still apply."
                    } else { "Ask before destructive actions. Separate shell and automation permissions also apply." },
                    confirm_dest,
                    palette,
                    move |_, cx| {
                        c_dest.settings.set_confirm_destructive_actions(!confirm_dest);
                        cx.refresh_windows();
                    },
                ))
                .child(toggle_row(
                    "tools-root-access",
                    Some(IconName::Terminal),
                    "Allow administrator requests",
                    format!("Allows requests to run PowerShell as administrator. Standard commands have separate controls. {elevation}."),
                    root_enabled,
                    palette,
                    move |_, cx| {
                        c_root.settings.set_root_access_enabled(!root_enabled);
                        cx.refresh_windows();
                    },
                ))
                .child(toggle_row(
                    "tools-unattended-root",
                    Some(IconName::TriangleAlert),
                    "Allow background PowerShell",
                    format!("{shell_state}. Requires Allow administrator requests. Schedules, heartbeats and workspace hooks can run commands without a prompt. Jobs can request administrator access. Default folder • {workspace}. See Recent Tool Audit below."),
                    unattended_root,
                    palette,
                    move |_, cx| {
                        c_unatt
                            .settings
                            .set_unattended_root_allowed(!unattended_root);
                        cx.refresh_windows();
                    },
                ))
            },
        ))
        // Per-Tool Switches Card (every tool uses a real pill_switch!)
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::TOOLS_SWITCHES),
            |card| {
                card.child(card_header(
                    IconName::Wrench,
                    "Per-Tool Enable / Disable",
                    Some("Toggle individual built-in tools exposed to the model."),
                    palette,
                ))
                .children(grouped.into_iter().map(|(category, ids)| {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(field_label(category, palette))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.0))
                                .children(ids.into_iter().map(|tool_id| {
                                    let enabled = ctrl.registry.is_tool_enabled(tool_id);
                                    let c_t = ctrl.clone();
                                    toggle_row_compact(
                                        format!("tool-sw-{tool_id}"),
                                        inputs.is_highlighted(&format!("tool-sw-{tool_id}")),
                                        tool_title(tool_id),
                                        Some(&format!("{} · {tool_id}", tool_scope(ctrl.registry.builtin_effect(tool_id), tool_id))),
                                        enabled,
                                        palette,
                                        move |_, cx| {
                                            c_t.settings.set_tool_enabled(tool_id, !enabled);
                                            cx.refresh_windows();
                                        },
                                    )
                                })),
                        )
                }))
            },
        ))
        // Recent Tool Audit Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::TOOLS_AUDIT),
            |card| {
                card.child(card_header(
                    IconName::Activity,
                    &format!("Recent Tool Audit ({} events)", trust.len()),
                    Some("Recent approvals & tool executions"),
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
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .text_size(px(11.5))
                        .font_family("JetBrains Mono")
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(format!("{} -> {} ({})", t.label, t.outcome, t.trigger))
                }))
            },
        ))
}

// ============================================================================
// 7. INTEGRATIONS (Email IMAP/SMTP + MCP HTTP & Stdio + Claude Desktop Import)
// ============================================================================

pub fn render_integrations(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    cx_app: &App,
) -> Div {
    let meta = section_meta(SettingsSection::Integrations);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        .child(render_browser_automation_card(ctrl, palette, inputs))
        .child(render_email_accounts_card(ctrl, palette, inputs, cx_app))
        .child(render_mcp_card(ctrl, palette, inputs))
}

fn render_browser_automation_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let engine = ctrl.settings.browser_engine();
    let is_chrome = engine == "chrome_cdp";
    let auto_launch = ctrl.settings.chrome_auto_launch();
    let vision_mode = ctrl.settings.vision_screenshot_mode();
    let live = ctrl.settings.live_observation();
    let observation_ctrl = ctrl.clone();
    let probe = read_recover(&inputs.chrome_probe_status).clone();
    let line = hairline(palette);

    let c_wv = ctrl.clone();
    let c_ch = ctrl.clone();
    let c_vis_eco = ctrl.clone();
    let c_vis_cmp = ctrl.clone();
    let c_vis_hd = ctrl.clone();
    let c_auto = ctrl.clone();
    let c_save = ctrl.clone();
    let c_launch = ctrl.clone();
    let c_probe = ctrl.clone();
    let port_in_save = inputs.chrome_debug_port.clone();
    let exe_in_save = inputs.chrome_exe_path.clone();
    let port_in_launch = inputs.chrome_debug_port.clone();
    let exe_in_launch = inputs.chrome_exe_path.clone();
    let port_in_probe = inputs.chrome_debug_port.clone();
    let exe_in_probe = inputs.chrome_exe_path.clone();
    let probe_slot_launch = inputs.chrome_probe_status.clone();
    let probe_slot_test = inputs.chrome_probe_status.clone();

    let (status_label, status_tone, status_detail) = match probe {
        Some(ref st) if st.connected => (
            format!(
                "Connected · {} tab{}",
                st.tabs.len(),
                if st.tabs.len() == 1 { "" } else { "s" }
            ),
            BadgeTone::Primary,
            format!("{} listening on 127.0.0.1:{}", st.browser_version, st.port),
        ),
        Some(ref st) => (
            "Not running".to_string(),
            BadgeTone::Neutral,
            st.error
                .clone()
                .unwrap_or_else(|| format!("Port {} is not listening.", st.port)),
        ),
        None => (
            if is_chrome { "Chrome CDP" } else { "WebView2" }.to_string(),
            if is_chrome {
                BadgeTone::Primary
            } else {
                BadgeTone::Neutral
            },
            if is_chrome {
                format!(
                    "Ready to attach or auto-launch Chrome on 127.0.0.1:{} (dedicated persistent profile).",
                    ctrl.settings.chrome_debug_port()
                )
            } else {
                "Using Gestu's built-in WebView2 browser pane. Switch to Chrome Debug Mode or type /chrome in Chat for full Google Chrome CDP control.".to_string()
            },
        ),
    };

    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::INTEGRATIONS_BROWSER),
        |card| {
            card.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap(px(10.0))
                    .child(card_header(
                        IconName::Globe,
                        "Browser Automation (WebView2 & Chrome Debug Mode)",
                        Some("Control Chrome via --remote-debugging-port (CDP) with zero mouse/keyboard hijack"),
                        palette,
                    ))
                    .child(status_badge(status_label, None, status_tone, palette)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(action_pill_icon(
                        "browser-mode-webview2",
                        Some(IconName::AppWindow),
                        "Built-in WebView2",
                        !is_chrome,
                        false,
                        palette,
                        move |_, cx| {
                            c_wv.settings.set_browser_engine("webview2");
                            cx.refresh_windows();
                        },
                    ))
                    .child(action_pill_icon(
                        "browser-mode-chrome",
                        Some(IconName::Globe),
                        "Google Chrome (Debug Mode / CDP)",
                        is_chrome,
                        false,
                        palette,
                        move |_, cx| {
                            c_ch.settings.set_browser_engine("chrome_cdp");
                            cx.refresh_windows();
                        },
                    )),
            )
            .child(
                div()
                    .p(px(10.0))
                    .rounded(px(GestuRadius::CHIP))
                    .bg(argb_to_hsla(palette.surface_container_low))
                    .border_1()
                    .border_color(line)
                    .text_size(px(12.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(status_detail),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w(px(130.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(field_label("Debug Port", palette))
                            .child(themed_input_box(
                                palette,
                                Input::new(&inputs.chrome_debug_port),
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(220.0))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(field_label("Chrome Executable (optional)", palette))
                            .child(themed_input_box(
                                palette,
                                Input::new(&inputs.chrome_exe_path),
                            )),
                    ),
            )
            .child(toggle_row(
                "live-observation",
                Some(IconName::AppWindow),
                "Live desktop and browser observation",
                format!(
                    "After a screenshot, monitor that display or tab locally during this turn for up to 15 seconds per request. Only requested views go to the model. {} stops control.",
                    gestu_win::hotkey::EMERGENCY_STOP_HOTKEY_LABEL,
                ),
                live,
                palette,
                move |_, cx| {
                    observation_ctrl.settings.set_live_observation(!live);
                    gestu_llm::control::interrupt();
                    cx.refresh_windows();
                },
            ))
            .child(toggle_row(
                "chrome-auto-launch",
                Some(IconName::Play),
                "Auto-launch Chrome in Debug Mode if not running",
                "Uses a dedicated persistent profile (<Gestu Data>\\chrome-debug-profile) so logins persist and your regular Chrome stays untouched.",
                auto_launch,
                palette,
                move |_, cx| {
                    c_auto.settings.set_chrome_auto_launch(!auto_launch);
                    cx.refresh_windows();
                },
            ))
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
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child("Vision Screenshot Size (Token Optimizer)"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("Controls full-viewport browser/desktop screenshot size (zoomed crops stay Hi-DPI). Unchanged frames are skipped automatically and older frames batch-prune to protect prompt caching."),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(action_pill_icon(
                                "vision-mode-eco",
                                None,
                                "Eco (1280px · lowest cost)",
                                vision_mode == "eco",
                                false,
                                palette,
                                move |_, cx| {
                                    c_vis_eco.settings.set_vision_screenshot_mode("eco");
                                    cx.refresh_windows();
                                },
                            ))
                            .child(action_pill_icon(
                                "vision-mode-compact",
                                None,
                                "Compact (1920px · balanced)",
                                vision_mode == "compact",
                                false,
                                palette,
                                move |_, cx| {
                                    c_vis_cmp.settings.set_vision_screenshot_mode("compact");
                                    cx.refresh_windows();
                                },
                            ))
                            .child(action_pill_icon(
                                "vision-mode-hd",
                                None,
                                "HD (2560px)",
                                vision_mode == "hd",
                                false,
                                palette,
                                move |_, cx| {
                                    c_vis_hd.settings.set_vision_screenshot_mode("hd");
                                    cx.refresh_windows();
                                },
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(action_pill_icon(
                        "chrome-launch-debug-btn",
                        Some(IconName::Play),
                        "Launch Chrome (Debug)",
                        true,
                        false,
                        palette,
                        move |_, cx| {
                            let port = port_in_launch
                                .read(cx)
                                .value()
                                .trim()
                                .parse::<u16>()
                                .unwrap_or(9222);
                            let exe = exe_in_launch.read(cx).value().trim().to_string();
                            c_launch.settings.set_chrome_debug_port(port);
                            c_launch.settings.set_chrome_exe_path(&exe);
                            c_launch.settings.set_browser_engine("chrome_cdp");
                            let c_bg = c_launch.clone();
                            let slot = probe_slot_launch.clone();
                            c_launch.runtime.spawn(async move {
                                match crate::chrome_cdp::launch_chrome_debug(
                                    port,
                                    &c_bg.data_dir,
                                    &exe,
                                    None,
                                )
                                .await
                                {
                                    Ok(st) => {
                                        let msg = format!(
                                            "Connected to {} on 127.0.0.1:{} ({} tabs).",
                                            st.browser_version,
                                            st.port,
                                            st.tabs.len()
                                        );
                                        *write_recover(&slot) = Some(st);
                                        let _ = c_bg.ui_tx.send(UiNotification::StatusMessage(msg));
                                    }
                                    Err(e) => {
                                        let _ = c_bg.ui_tx.send(UiNotification::StatusMessage(e));
                                    }
                                }
                                let _ = c_bg.ui_tx.send(UiNotification::Refresh);
                            });
                            cx.refresh_windows();
                        },
                    ))
                    .child(action_pill_icon(
                        "chrome-probe-btn",
                        Some(IconName::RefreshCw),
                        "Test Connection",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            let port = port_in_probe
                                .read(cx)
                                .value()
                                .trim()
                                .parse::<u16>()
                                .unwrap_or(9222);
                            let exe = exe_in_probe.read(cx).value().trim().to_string();
                            c_probe.settings.set_chrome_debug_port(port);
                            c_probe.settings.set_chrome_exe_path(&exe);
                            let c_bg = c_probe.clone();
                            let slot = probe_slot_test.clone();
                            c_probe.runtime.spawn(async move {
                                let st = crate::chrome_cdp::probe_chrome(port).await;
                                let msg = if st.connected {
                                    format!(
                                        "Chrome CDP connected: {} ({} tabs on port {}).",
                                        st.browser_version,
                                        st.tabs.len(),
                                        st.port
                                    )
                                } else {
                                    st.error
                                        .clone()
                                        .unwrap_or_else(|| format!("Port {port} not responding."))
                                };
                                *write_recover(&slot) = Some(st);
                                let _ = c_bg.ui_tx.send(UiNotification::StatusMessage(msg));
                                let _ = c_bg.ui_tx.send(UiNotification::Refresh);
                            });
                        },
                    ))
                    .child(action_pill_icon(
                        "chrome-save-btn",
                        Some(IconName::Save),
                        "Save Settings",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            let port = port_in_save
                                .read(cx)
                                .value()
                                .trim()
                                .parse::<u16>()
                                .unwrap_or(9222);
                            let exe = exe_in_save.read(cx).value().trim().to_string();
                            c_save.settings.set_chrome_debug_port(port);
                            c_save.settings.set_chrome_exe_path(&exe);
                            let _ = c_save.ui_tx.send(UiNotification::StatusMessage(format!(
                                "Browser automation settings saved (Chrome CDP port {port})."
                            )));
                            cx.refresh_windows();
                        },
                    )),
            )
        },
    )
}

fn render_email_accounts_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    cx_app: &App,
) -> Div {
    let accounts = ctrl.email_store.list_redacted();
    let typed_email = inputs.email_address.read(cx_app).value().trim().to_string();
    let detected = detect_email_provider(&typed_email);
    let line = hairline(palette);

    let c_add = ctrl.clone();
    let em_in = inputs.email_address.clone();
    let pw_in = inputs.email_password.clone();

    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::INTEGRATIONS_EMAIL),
        |card| {
            card.child(card_header(
                IconName::Mail,
                "Email Accounts (IMAP / SMTP)",
                Some("Encrypted email credentials (DPAPI)"),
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
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(220.0))
                            .child(themed_input_box(palette, Input::new(&inputs.email_address))),
                    )
                    .child(div().flex_1().min_w(px(200.0)).child(themed_input_box(
                        palette,
                        Input::new(&inputs.email_password).mask_toggle(),
                    )))
                    .child(action_pill_icon(
                        "email-add-btn",
                        Some(IconName::Plus),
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
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_alpha(palette.secondary_container, 0.75))
                        .text_size(px(11.5))
                        .text_color(argb_to_hsla(palette.on_secondary_container))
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
                    .rounded(px(GestuRadius::CONTROL))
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
                    .child(action_pill_icon(
                        format!("email-del-{}", acc.id),
                        Some(IconName::Trash),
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
        },
    )
}

/// Imports Claude Desktop MCP servers from a user-selected JSON config file, deduplicating by name.
pub fn import_claude_mcp_from_file(
    ctrl: &Arc<AppController>,
    path: &Path,
) -> Result<(usize, usize), String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("Could not read file: {e}"))?;
    let mut notes = Vec::new();
    let drafts = parse_claude_config_json(&raw, path, &mut notes);
    if drafts.is_empty() {
        return Err(notes
            .into_iter()
            .next()
            .unwrap_or_else(|| "No mcpServers entries found in JSON file.".into()));
    }

    let mut existing = ctrl.settings.mcp_servers();
    let mut existing_names: HashSet<String> = existing
        .iter()
        .map(|s| s.name.trim().to_ascii_lowercase())
        .collect();

    let mut added = 0usize;
    let mut skipped = 0usize;
    for d in drafts {
        let key = d.name.trim().to_ascii_lowercase();
        if existing_names.insert(key) {
            existing.push(McpServerConfig {
                id: uuid::Uuid::new_v4().to_string(),
                name: d.name,
                url: d.url,
                headers: d.headers,
                is_enabled: true,
                require_write_confirmation: true,
                transport_type: d.transport,
                command: d.command,
                args: d.args,
                env: d.env,
                cwd: String::new(),
                oauth: None,
            });
            added += 1;
        } else {
            skipped += 1;
        }
    }
    if added > 0 {
        ctrl.settings.set_mcp_servers(&existing);
        ctrl.sync_mcp_servers();
    }
    Ok((added, skipped))
}

fn render_mcp_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let servers = ctrl.settings.mcp_servers();
    let presets = ctrl.popular_mcp_list();
    let statuses = read_recover(&ctrl.mcp_statuses).clone();
    let is_stdio = *read_recover(&inputs.mcp_transport_stdio);
    let preset_open = *read_recover(&inputs.mcp_preset_open);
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
    let c_imp_file = ctrl.clone();
    let c_sync = ctrl.clone();
    let n_in = inputs.mcp_name.clone();
    let u_in = inputs.mcp_url.clone();
    let cmd_in = inputs.mcp_cmd.clone();
    let args_in = inputs.mcp_args.clone();
    let tr_add = inputs.mcp_transport_stdio.clone();

    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::INTEGRATIONS_MCP),
        |card| {
            card.child(card_header(
                IconName::Server,
                "MCP Servers (HTTP + Stdio)",
                Some("HTTP & stdio MCP servers"),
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
                            *write_recover(&tr_http) = false;
                            cx.refresh_windows();
                        },
                    ))
                    .child(chip_pill(
                        "mcp-mode-stdio",
                        "Stdio Process",
                        is_stdio,
                        palette,
                        move |_, cx| {
                            *write_recover(&tr_stdio) = true;
                            cx.refresh_windows();
                        },
                    )),
            )
            // Add form + Claude Desktop Import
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
                    .child(action_pill_icon(
                        "add-mcp-btn",
                        Some(IconName::Plus),
                        if is_stdio { "Add Stdio" } else { "Add HTTP" },
                        true,
                        false,
                        palette,
                        move |window, cx| {
                            let name = n_in.read(cx).value().trim().to_string();
                            let stdio = *read_recover(&tr_add);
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
                                            oauth: None,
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
                                            oauth: None,
                                        },
                                        c_add.clone(),
                                    );
                                    n_in.update(cx, |s, c| s.set_value("", window, c));
                                    u_in.update(cx, |s, c| s.set_value("", window, c));
                                }
                            }
                        },
                    ))
                    .child(action_pill_icon(
                        "import-claude-btn",
                        Some(IconName::Download),
                        "Import from Claude Desktop",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            // First probe default %APPDATA%\Claude\claude_desktop_config.json (+ MSIX Store)
                            let added = c_imp.import_claude_mcp(c_imp.clone());
                            if added > 0 {
                                let _ = c_imp.ui_tx.send(UiNotification::StatusMessage(format!(
                                    "Imported {added} MCP server(s) from Claude Desktop"
                                )));
                                cx.refresh_windows();
                            } else {
                                // Fallback: let user pick claude_desktop_config.json manually
                                let c_pick = c_imp.clone();
                                crate::dialogs::run(
                                    cx,
                                    || {
                                        rfd::FileDialog::new()
                                            .set_title("Select claude_desktop_config.json")
                                            .add_filter("Claude Desktop Config", &["json"])
                                            .pick_file()
                                    },
                                    move |path, cx| {
                                        let msg = match import_claude_mcp_from_file(&c_pick, &path) {
                                            Ok((added, skipped)) if skipped > 0 => format!(
                                                "Imported {added} MCP server(s) ({skipped} duplicate skipped)"
                                            ),
                                            Ok((added, _)) => format!(
                                                "Imported {added} MCP server(s) from {}",
                                                path.display()
                                            ),
                                            Err(e) => format!("Claude Desktop import failed: {e}"),
                                        };
                                        let _ = c_pick
                                            .ui_tx
                                            .send(UiNotification::StatusMessage(msg));
                                        cx.refresh_windows();
                                    },
                                );
                            }
                        },
                    ))
                    .child(action_pill_icon(
                        "import-claude-file-btn",
                        Some(IconName::FolderOpen),
                        "Pick Config...",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            let c_pick = c_imp_file.clone();
                            crate::dialogs::run(
                                cx,
                                || {
                                    rfd::FileDialog::new()
                                        .set_title("Select claude_desktop_config.json")
                                        .add_filter("JSON Config", &["json"])
                                        .pick_file()
                                },
                                move |path, cx| {
                                    let msg = match import_claude_mcp_from_file(&c_pick, &path) {
                                        Ok((added, skipped)) if skipped > 0 => format!(
                                            "Imported {added} MCP server(s) ({skipped} duplicate skipped)"
                                        ),
                                        Ok((added, _)) => format!(
                                            "Imported {added} MCP server(s) from {}",
                                            path.display()
                                        ),
                                        Err(e) => format!("Claude Desktop import failed: {e}"),
                                    };
                                    let _ = c_pick
                                        .ui_tx
                                        .send(UiNotification::StatusMessage(msg));
                                    cx.refresh_windows();
                                },
                            );
                        },
                    ))
                    .child(action_pill_icon(
                        "sync-mcp-btn",
                        Some(IconName::RefreshCw),
                        "Sync All",
                        false,
                        false,
                        palette,
                        move |_, _| {
                            c_sync.sync_mcp_servers();
                        },
                    )),
            )
            // Configured MCP servers (real pill_switch!)
            .children(servers.iter().map(|s| {
                let sid = s.id.clone();
                let sid_toggle = s.id.clone();
                let enabled = s.is_enabled;
                let tr_badge = if s.is_stdio() { "STDIO" } else { "HTTP" };
                let (st_label, st_tone) = match statuses.get(&sid) {
                    Some(McpServerStatus::Connected(n)) => {
                        (format!("Connected ({n} tools)"), BadgeTone::Ok)
                    }
                    Some(McpServerStatus::Disconnected) => {
                        ("Disconnected".to_string(), BadgeTone::Neutral)
                    }
                    Some(McpServerStatus::Error(e)) => (format!("Error: {e}"), BadgeTone::Error),
                    None => ("Pending".to_string(), BadgeTone::Info),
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
                    .gap(px(10.0))
                    .p(px(10.0))
                    .rounded(px(GestuRadius::CHIP))
                    .border_1()
                    .border_color(line)
                    .bg(argb_to_hsla(palette.surface_container))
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(status_badge(
                                        tr_badge,
                                        None,
                                        if s.is_stdio() {
                                            BadgeTone::Secondary
                                        } else {
                                            BadgeTone::Primary
                                        },
                                        palette,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(s.name.clone()),
                                    )
                                    .child(status_badge(st_label, None, st_tone, palette)),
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
                            .items_center()
                            .gap(px(8.0))
                            .flex_shrink_0()
                            .child(inputs.is_highlighted(&format!("mcp-en-{}", s.id)).control(pill_switch(
                                format!("mcp-en-{}", s.id),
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
                            ), Some(enabled)))
                            .child(action_pill_icon(
                                format!("rem-mcp-{}", s.id),
                                Some(IconName::Trash),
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
            .child({
                let preset_slot_toggle = inputs.mcp_preset_open.clone();
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(action_pill_icon(
                        "add-popular-mcp-btn",
                        Some(if preset_open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        }),
                        "Add popular server",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            let mut slot = write_recover(&preset_slot_toggle);
                            *slot = !*slot;
                            drop(slot);
                            cx.refresh_windows();
                        },
                    ))
                    .when(preset_open, |el| {
                        el.child(
                            div()
                                .w_full()
                                .max_h(px(280.0))
                                .overflow_y_scrollbar()
                                .p(px(6.0))
                                .rounded(px(GestuRadius::CARD))
                                .border_1()
                                .border_color(argb_to_hsla(palette.outline_variant))
                                .bg(argb_to_hsla(palette.surface_container))
                                .shadow_lg()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .children(presets.into_iter().map(|p| {
                                    let c_p = ctrl.clone();
                                    let name = p.name;
                                    let preset_slot = inputs.mcp_preset_open.clone();
                                    div()
                                        .id(SharedString::from(format!("preset-{name}")))
                                        .cursor_pointer()
                                        .w_full()
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .rounded(px(GestuRadius::CONTROL))
                                        .hover(|s| {
                                            s.bg(argb_to_hsla(palette.surface_container_high))
                                        })
                                        .text_size(px(12.5))
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .on_click(move |_, _, cx| {
                                            c_p.add_mcp_server(p.to_config(None), c_p.clone());
                                            *write_recover(&preset_slot) = false;
                                            cx.refresh_windows();
                                        })
                                        .child(format!("+ {name}"))
                                })),
                        )
                    })
            })
            // MCP Stderr Diagnostics (recessed terminal surface)
            .child(field_label("MCP Stderr Diagnostics:", palette))
            .child(
                div()
                    .w_full()
                    .max_h(px(160.0))
                    .overflow_y_scrollbar()
                    .p(px(10.0))
                    .rounded(px(GestuRadius::CONTROL))
                    .border_1()
                    .border_color(line)
                    .bg(argb_to_hsla(palette.surface_container_lowest))
                    .font_family("JetBrains Mono")
                    .text_size(px(11.0))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .when(stderr_map.values().all(Vec::is_empty), |el| {
                        el.child(
                            div()
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("No stdio MCP stderr output captured."),
                        )
                    })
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
        },
    )
}

// ============================================================================
// 8. SKILLS
// ============================================================================

pub fn render_skills(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::Skills);
    let skills = ctrl.skills.list_skills();
    let enabled_count = skills.iter().filter(|s| s.enabled).count();
    let approx_index_tok = (enabled_count * 96).div_ceil(4);
    let include_external = ctrl.settings.include_external_skills();
    let line = hairline(palette);
    let c_ext = ctrl.clone();
    let c_install = ctrl.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::SKILLS_LIST),
            |card| {
                card.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_start()
                        .justify_between()
                        .gap(px(10.0))
                        .child(card_header(
                            IconName::WandSparkles,
                            &format!("Installed Skills ({} · {} enabled)", skills.len(), enabled_count),
                            Some(&format!(
                                "On-demand workflows via /skill (~{approx_index_tok} tok index)"
                            )),
                            palette,
                        ))
                        .child(action_pill_icon(
                            "skills-install-btn",
                            Some(if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::CustomSkills) {
                                IconName::Lock
                            } else {
                                IconName::Plus
                            }),
                            if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::CustomSkills) {
                                "Install SKILL.md · Pro"
                            } else {
                                "Install SKILL.md..."
                            },
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                if c_install.is_feature_locked(gestu_llm::pro::ProFeature::CustomSkills) {
                                    c_install.notify_feature_locked(gestu_llm::pro::ProFeature::CustomSkills);
                                    cx.refresh_windows();
                                    return;
                                }
                                let c_install = c_install.clone();
                                crate::dialogs::run(
                                    cx,
                                    || {
                                        rfd::FileDialog::new()
                                            .add_filter("Skill Markdown", &["md"])
                                            .pick_file()
                                    },
                                    move |path, _| {
                                        let c_bg = c_install.clone();
                                        c_install.runtime.spawn_blocking(move || {
                                            let msg = match std::fs::read_to_string(&path)
                                                .map_err(|e| e.to_string())
                                                .and_then(|raw| c_bg.skills.install_skill(&raw))
                                            {
                                                Ok(sk) => format!("Installed skill '/{}'", sk.id),
                                                Err(e) => format!("Skill install failed: {e}"),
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
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(12.0))
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("Include external CLI skills (~/.claude/skills & ~/.agents/skills)"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child("Off by default so third-party CLI skills don't bloat Gestu's prompt index. Gestu's own skills and active workspace skills stay enabled."),
                                ),
                        )
                        .child(pill_switch(
                            "skills-include-external",
                            include_external,
                            palette,
                            move |_, cx| {
                                c_ext.settings.set_include_external_skills(!include_external);
                                cx.refresh_windows();
                            },
                        )),
                )
                .children(skills.into_iter().map(|sk| {
                    let sid_en = sk.id.clone();
                    let sid_del = sk.id.clone();
                    let enabled = sk.enabled;
                    let is_external = ctrl.skills.is_external_home_skill(&sk);
                    let can_delete = sk.source == SkillSource::LocalData && !is_external;
                    let (source_lbl, source_tone) = match sk.source {
                        SkillSource::Bundled => ("Bundled", BadgeTone::Neutral),
                        SkillSource::LocalData if is_external => ("External", BadgeTone::Neutral),
                        SkillSource::LocalData => ("Local", BadgeTone::Primary),
                        SkillSource::Workspace => ("Workspace", BadgeTone::Secondary),
                    };
                    let c_en = ctrl.clone();
                    let c_del = ctrl.clone();

                    div()
                        .w_full()
                        .min_w_0()
                        .p(px(12.0))
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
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
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(format!("{} (/{})", sk.display_name, sk.id)),
                                        )
                                        .child(status_badge(source_lbl, None, source_tone, palette)),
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
                                .items_center()
                                .gap(px(8.0))
                                .flex_shrink_0()
                                .child(inputs.is_highlighted(&format!("sk-en-{}", sk.id)).control(pill_switch(
                                    format!("sk-en-{}", sk.id),
                                    enabled,
                                    palette,
                                    move |_, cx| {
                                        c_en.skills.set_enabled(&sid_en, !enabled);
                                        cx.refresh_windows();
                                    },
                                ), Some(enabled)))
                                .when(can_delete, |el| {
                                    el.child(action_pill_icon(
                                        format!("sk-del-{}", sk.id),
                                        Some(IconName::Trash),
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
            },
        ))
}

// ============================================================================
// 9. DEVELOPER & DIAGNOSTICS (Telemetry -> Stats, App Updates, Logs, Onboarding)
// ============================================================================

pub fn render_developer(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::Developer);
    let (reply_count, total_in, total_out, est_cost) = ctrl.usage_stats_summary();
    let total_tokens = total_in.saturating_add(total_out);
    let logs = ctrl.diagnostics.snapshot();
    let update_state = read_recover(&inputs.update_state).clone();
    let pairing_info = read_recover(&inputs.pairing_info).clone();
    let paired_devices = ctrl.settings.paired_devices();
    let line = hairline(palette);

    let c_stats = ctrl.clone();
    let c_check_upd = ctrl.clone();
    let upd_auto_enabled = ctrl.settings.update_check_enabled();
    let c_upd_auto = ctrl.clone();
    let wire_tap_enabled = ctrl.settings.live_wire_tap_enabled();
    let wire_tap_endpoint = ctrl.settings.live_wire_tap_endpoint();
    let c_wire_tap = ctrl.clone();
    let upd_slot = inputs.update_state.clone();
    let c_clear = ctrl.clone();
    let c_export = ctrl.clone();
    let c_onboard = ctrl.clone();
    let c_pair = ctrl.clone();
    let pair_slot = inputs.pairing_info.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        // Experimental: Subscription Sign-Ins (OpenAI OAuth PKCE + Official CLI Bridges)
        .child(super::experimental_auth_panel::render(ctrl, palette, inputs))
        // Usage & Cost Telemetry Summary Card -> routes to AppRoute::Ledger
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::DEV_TELEMETRY),
            |card| {
                card.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(card_header(
                            IconName::ChartColumn,
                            "Usage & Cost Telemetry",
                            Some("Token volume, cost & history"),
                            palette,
                        ))
                        .child(action_pill_icon(
                            "dev-open-stats-route",
                            Some(IconName::ArrowRight),
                            "Open Usage & Telemetry →",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                *c_stats.active_route.write().unwrap() = AppRoute::Ledger;
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .p(px(12.0))
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(14.0))
                                .child(compact_metric("Replies", &reply_count.to_string(), palette))
                                .child(compact_metric(
                                    "Total Tokens",
                                    &format_compact_tokens(total_tokens),
                                    palette,
                                ))
                                .child(compact_metric(
                                    "Est. Cost",
                                    &format_cost_usd(est_cost),
                                    palette,
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_family("JetBrains Mono")
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(format!(
                                    "{} in · {} out",
                                    format_compact_tokens(total_in),
                                    format_compact_tokens(total_out)
                                )),
                        ),
                )
            },
        ))
        // Context Mind Live Wire Tap Card (streams sanitized turns to http://127.0.0.1:8795/tap/ingest)
        .child(settings_card_with(palette, false, |card| {
            card.child(card_header(
                IconName::BrainCircuit,
                "Context Mind Live Wire Tap",
                Some("Stream sanitized turn prompts, tools, cache hits & subagents to Context Mind Studio"),
                palette,
            ))
            .child(toggle_row(
                "dev-wire-tap-toggle",
                Some(IconName::Activity),
                "Stream live turns to Context Mind",
                "Localhost only (zero API keys, off under Total Privacy Mode)",
                wire_tap_enabled,
                palette,
                move |_, cx| {
                    let next = !wire_tap_enabled;
                    c_wire_tap.settings.set_live_wire_tap_enabled(next);
                    cx.refresh_windows();
                },
            ))
            .child(
                div()
                    .w_full()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(GestuRadius::CHIP))
                    .border_1()
                    .border_color(line)
                    .bg(argb_to_hsla(palette.surface_container))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_family("JetBrains Mono")
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(wire_tap_endpoint.clone()),
                    )
                    .child(status_badge(
                        if wire_tap_enabled { "Streaming" } else { "Off" },
                        Some(if wire_tap_enabled {
                            IconName::CircleCheck
                        } else {
                            IconName::Circle
                        }),
                        if wire_tap_enabled {
                            BadgeTone::Ok
                        } else {
                            BadgeTone::Neutral
                        },
                        palette,
                    )),
            )
        }))
        // App Updates Card (Gestu website via gestu_win::updater)
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::DEV_UPDATES),
            |card| {
                card.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(px(10.0))
                        .child(card_header(
                            IconName::Download,
                            "App Updates",
                            Some("Check gestu.ca for new Windows versions"),
                            palette,
                        ))
                        .when(!update_state.busy(), |row| {
                            row.child(action_pill_icon(
                                "dev-check-updates-btn",
                                Some(IconName::RefreshCw),
                                "Check for Updates",
                                true,
                                false,
                                palette,
                                move |_, cx| {
                                    if read_recover(&upd_slot).busy() {
                                        return;
                                    }
                                    if c_check_upd.settings.total_privacy_mode() {
                                        *write_recover(&upd_slot) = UpdateUiState::Error(
                                            UpdateCheckError::PrivacyModeBlocked.to_string(),
                                        );
                                        cx.refresh_windows();
                                        return;
                                    }
                                    *write_recover(&upd_slot) = UpdateUiState::Checking;
                                    cx.refresh_windows();
                                    let c_bg = c_check_upd.clone();
                                    let slot_bg = upd_slot.clone();
                                    c_check_upd.runtime.spawn(async move {
                                        let res = check_for_update(env!("CARGO_PKG_VERSION")).await;
                                        let next_state = match res {
                                            Ok(info) => {
                                                c_bg.refresh_update_available(
                                                    info.update_available.then_some(info.clone()),
                                                );
                                                UpdateUiState::Checked(info)
                                            }
                                            Err(e) => UpdateUiState::Error(e.to_string()),
                                        };
                                        *write_recover(&slot_bg) = next_state;
                                        let _ = c_bg.ui_tx.send(UiNotification::Refresh);
                                    });
                                },
                            ))
                        }),
                )
                .child(toggle_row(
                    "dev-auto-update-toggle",
                    Some(IconName::RefreshCw),
                    "Check for updates automatically",
                    "",
                    upd_auto_enabled,
                    palette,
                    move |_, cx| {
                        let next = !upd_auto_enabled;
                        c_upd_auto.settings.set_update_check_enabled(next);
                        if next {
                            c_upd_auto.spawn_update_check();
                        }
                        cx.refresh_windows();
                    },
                ))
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
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(8.0))
                                .child(status_badge(
                                    format!("Current: v{}", env!("CARGO_PKG_VERSION")),
                                    None,
                                    BadgeTone::Neutral,
                                    palette,
                                ))
                                .child(match &update_state {
                                    UpdateUiState::Idle => status_badge(
                                        "Not checked yet",
                                        None,
                                        BadgeTone::Neutral,
                                        palette,
                                    ),
                                    UpdateUiState::Checking => status_badge(
                                        "Checking gestu.ca…",
                                        Some(IconName::LoaderCircle),
                                        BadgeTone::Info,
                                        palette,
                                    ),
                                    UpdateUiState::Checked(info) if info.update_available => {
                                        status_badge(
                                            format!("Update available: v{}", info.latest),
                                            Some(IconName::Sparkles),
                                            BadgeTone::Primary,
                                            palette,
                                        )
                                    }
                                    UpdateUiState::Checked(info) => status_badge(
                                        format!("Up to date (latest v{})", info.latest),
                                        Some(IconName::CircleCheck),
                                        BadgeTone::Ok,
                                        palette,
                                    ),
                                    UpdateUiState::Downloading(pct, _) => status_badge(
                                        if *pct == u8::MAX {
                                            "Downloading…".to_string()
                                        } else {
                                            format!("Downloading… {pct}%")
                                        },
                                        Some(IconName::LoaderCircle),
                                        BadgeTone::Info,
                                        palette,
                                    ),
                                    UpdateUiState::Installing => status_badge(
                                        "Windows Installer is running", None, BadgeTone::Info, palette,
                                    ),
                                    UpdateUiState::Installed => status_badge(
                                        "Update installed. Restart Gestu.", None, BadgeTone::Ok, palette,
                                    ),
                                    UpdateUiState::Downloaded(..) => status_badge(
                                        "Download ready",
                                        Some(IconName::CircleCheck),
                                        BadgeTone::Ok,
                                        palette,
                                    ),
                                    UpdateUiState::DownloadFailed(..) => status_badge(
                                        "Update interrupted",
                                        Some(IconName::CircleAlert),
                                        BadgeTone::Warn,
                                        palette,
                                    ),
                                    UpdateUiState::Error(_) => status_badge(
                                        "Check failed",
                                        Some(IconName::CircleAlert),
                                        BadgeTone::Warn,
                                        palette,
                                    ),
                                }),
                        )
                        .when_some(
                            match &update_state {
                                UpdateUiState::Error(err)
                                | UpdateUiState::DownloadFailed(_, err) => Some(err.clone()),
                                _ => None,
                            },
                            |el, err| {
                                el.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.error))
                                        .child(err),
                                )
                            },
                        )
                        .when_some(
                            match &update_state {
                                UpdateUiState::Checked(info) => Some(info.clone()),
                                _ => None,
                            },
                            |el, info| {
                                let rel_url = info.release_url.clone();
                                let notes_snippet: String = info
                                    .release_notes
                                    .lines()
                                    .map(str::trim)
                                    .filter(|l| !l.is_empty())
                                    .take(3)
                                    .collect::<Vec<_>>()
                                    .join(" · ");
                                el.when(!notes_snippet.is_empty(), |inner| {
                                    inner.child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(notes_snippet),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_wrap()
                                        .gap(px(8.0))
                                        .when(!rel_url.is_empty(), |row| {
                                            let u = rel_url.clone();
                                            row.child(action_pill_icon(
                                                "dev-open-release-url",
                                                Some(IconName::ExternalLink),
                                                "Open Release Notes",
                                                false,
                                                false,
                                                palette,
                                                move |_, _| {
                                                    open_external_url(&u);
                                                },
                                            ))
                                        })
                                )
                            },
                        )
                        .when_some(update_state.action(), |card, action| {
                            let (id, label) = match action {
                                UpdateAction::Download => ("dev-download-msi-btn", "Download update"),
                                UpdateAction::Cancel => ("dev-cancel-msi-btn", "Cancel download"),
                                UpdateAction::Install => ("dev-install-msi-btn", "Install update"),
                                UpdateAction::Retry => ("dev-retry-msi-btn", "Download again"),
                            };
                            let controller = ctrl.clone();
                            let slot = inputs.update_state.clone();
                            card.child(action_pill_icon(
                                id, None, label, true, false, palette,
                                move |_, cx| {
                                    run_update_action(&controller, &slot, action);
                                    cx.refresh_windows();
                                },
                            ))
                        }),
                )
            },
        ))
        // Pair Phone Card (S8b: mobile pairing code + LAN endpoint)
        .child(settings_card_with(palette, false, |card| {
            card.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(px(10.0))
                    .child(card_header(
                        IconName::Key,
                        "Pair phone",
                        Some("Use encrypted LAN for approvals. Relay also supports chat and memory sync."),
                        palette,
                    ))
                    .child({
                        let c_relay = ctrl.clone();
                        let slot_relay = inputs.pairing_info.clone();
                        action_pill_icon(
                            "dev-pair-relay-btn",
                            Some(IconName::Key),
                            "Pair via relay",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                let c_bg = c_relay.clone();
                                let slot_bg = slot_relay.clone();
                                c_relay.runtime.spawn(async move {
                                    let text = match c_bg.start_relay_pairing().await {
                                        Ok(code) => format!(
                                            "In Gestu mobile, connect via relay with code {code} (valid 5 minutes)."
                                        ),
                                        Err(e) => e,
                                    };
                                    *write_recover(&slot_bg) = Some(text);
                                    let _ = c_bg.ui_tx.send(UiNotification::Refresh);
                                });
                                cx.refresh_windows();
                            },
                        )
                    })
                    .child(action_pill_icon(
                        "dev-pair-phone-btn",
                        Some(IconName::Key),
                        "Pair phone",
                        true,
                        false,
                        palette,
                        move |_, cx| {
                            let text = match c_pair.start_mobile_pairing() {
                                Ok(offer) => format!(
                                    "On my network   ·   {}   ·   Code {}   ·   Valid for 3 minutes\nFingerprint   {}\nPair only if all eight groups match on your phone.",
                                    offer.address, offer.code, offer.fingerprint
                                ),
                                Err(e) => e,
                            };
                            *write_recover(&pair_slot) = Some(text);
                            cx.refresh_windows();
                        },
                    )),
            )
            .when_some(pairing_info, |card, info| {
                card.child(
                    div()
                        .w_full()
                        .mt(px(8.0))
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(info),
                )
            })
            .when_some(ctrl.settings.relay_pairing(), |card, pair| {
                card.child(relay_controls(ctrl, palette, pair.device_id))
            })
            .when(!paired_devices.is_empty(), |card| {
                let mut col = card.child(
                    div()
                        .w_full()
                        .mt(px(10.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0)),
                );
                for dev in &paired_devices {
                    let c_revoke = ctrl.clone();
                    let dev_id = dev.id.clone();
                    let date = chrono::DateTime::from_timestamp_millis(dev.created_at_epoch_ms)
                        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string())
                        .unwrap_or_default();
                    col = col.child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(dev.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(date),
                                    ),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("dev-revoke-{}", dev.id)))
                                    .cursor_pointer()
                                    .flex_shrink_0()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(GestuRadius::CONTROL))
                                    .border_1()
                                    .border_color(line)
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .text_size(px(12.0))
                                    .text_color(argb_to_hsla(palette.error))
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .on_click(move |_, _, cx| {
                                        c_revoke.revoke_mobile_device(&dev_id);
                                        cx.refresh_windows();
                                    })
                                    .child("Revoke"),
                            ),
                    );
                }
                col
            })
        }))
        .child(super::sync_panel::render(ctrl,palette,inputs))
        // Diagnostics Log Viewer Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::DEV_LOGS),
            |card| {
                card.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(px(8.0))
                        .child(card_header(
                            IconName::Terminal,
                            &format!("Diagnostics Log Viewer ({} entries)", logs.len()),
                            Some("Live diagnostics log"),
                            palette,
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(action_pill_icon(
                                    "dev-export-logs",
                                    Some(IconName::Download),
                                    "Export .txt...",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        let c_export = c_export.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || {
                                                rfd::FileDialog::new()
                                                    .set_file_name("gestu-diagnostics.txt")
                                                    .save_file()
                                            },
                                            move |path, _| {
                                                let c_bg = c_export.clone();
                                                c_export.runtime.spawn_blocking(move || {
                                                    let text = c_bg.diagnostics.export_text();
                                                    let msg = match std::fs::write(&path, text) {
                                                        Ok(()) => format!(
                                                            "Exported diagnostics to {}",
                                                            path.display()
                                                        ),
                                                        Err(e) => format!("Export failed: {e}"),
                                                    };
                                                    let _ = c_bg
                                                        .ui_tx
                                                        .send(UiNotification::StatusMessage(msg));
                                                    let _ = c_bg.ui_tx.send(UiNotification::Refresh);
                                                });
                                            },
                                        );
                                    },
                                ))
                                .child(action_pill_icon(
                                    "dev-clear-logs",
                                    Some(IconName::Trash),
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
                        .rounded(px(GestuRadius::CONTROL))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container_lowest))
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
                )
            },
        ))
        // Onboarding Replay Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::DEV_ONBOARDING),
            |card| {
                card.child(card_header(
                    IconName::Compass,
                    "FirstNight Onboarding",
                    Some("Replay the setup wizard"),
                    palette,
                ))
                .child(
                    div().flex().flex_row().child(action_pill_icon(
                        "dev-replay-onboarding",
                        Some(IconName::Play),
                        "Replay FirstNight Setup",
                        true,
                        false,
                        palette,
                        move |_, cx| {
                            let _ = c_onboard.ui_tx.send(UiNotification::ShowOnboarding);
                            cx.refresh_windows();
                        },
                    )),
                )
            },
        ))
}

fn compact_metric(label: &str, value: &str, palette: &GestuPalette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(15.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.primary))
                .child(value.to_string()),
        )
}

fn format_compact_tokens(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mcp_presets_pin_add_popular_server_dropdown() {
        let src = include_str!("sections_platform.rs");
        assert!(src.contains("\"Add popular server\""));
        let old_label = ["One-Click Popular", " Presets:"].concat();
        assert!(!src.contains(&old_label));
    }

    #[test]
    fn desktop_list_apps_has_friendly_label_and_desktop_control_category() {
        assert_eq!(super::tool_title("desktop_list_apps"), "List installed apps");
        assert_eq!(
            super::categorize_tool("desktop_list_apps"),
            "Desktop Control"
        );
    }
}

#[cfg(test)]
mod update_actions {
    use super::*;
    #[test]
    fn actions_follow_the_download_lifecycle() {
        let json = serde_json::json!({
            "versionName":"3.2.3", "sizeBytes":1, "sha256":"aa".repeat(32),
            "versionedMsiUrl":"https://dl.gestu.ca/Gestu-3.2.3.msi",
            "notesUrl":"https://gestu.ca/changelog/#v3.2.3-win"
        });
        let info = |v| gestu_win::updater::parse_windows_manifest(&json.to_string(), v).unwrap();
        for current in ["3.2.3", "3.2.4", "3.2.5", "3.2.6", "3.2.7", "3.2.8", "3.2.9", "3.2.10", "3.2.11", "3.2.12", "3.2.13", "3.2.14", "3.2.15", "3.2.16", "3.2.17", "3.2.18"] {
            assert!(UpdateUiState::Checked(info(current)).action().is_none());
        }
        let newer = info("3.2.2");
        assert!(matches!(
            UpdateUiState::Checked(newer.clone()).action(),
            Some(UpdateAction::Download)
        ));
        let busy = UpdateUiState::Downloading(50, Arc::default());
        assert!(matches!(busy.action(), Some(UpdateAction::Cancel)));
        assert!(busy.busy());
        let ready = UpdateUiState::Downloaded(newer.clone(), "Gestu-3.2.3.msi".into());
        assert!(matches!(ready.action(), Some(UpdateAction::Install)));
        let failed = UpdateUiState::DownloadFailed(newer, "checksum".into());
        assert!(matches!(failed.action(), Some(UpdateAction::Retry)));
        assert!(UpdateUiState::Installing.busy());
        assert!(UpdateUiState::Installing.action().is_none());
    }
}
