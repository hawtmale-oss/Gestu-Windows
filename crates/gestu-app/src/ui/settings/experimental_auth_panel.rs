//! Experimental Subscription Sign-Ins card rendered inside Settings -> Developer & Diagnostics.
//!
//! Strictly subscription-only (no static pay-as-you-go API key pasting):
//! 1. Official OpenAI "Sign in with ChatGPT" (SIWC) OAuth 2.0 + PKCE loopback flow.
//! 2. Official unmodified CLI bridges for Claude Code (`claude`), Codex CLI (`codex`),
//!    and Gemini CLI (`gemini`).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use chrono::Utc;
use gestu_llm::subscription_auth::{
    OPENAI_SIWC_DEFAULT_MODEL, OPENAI_SIWC_INSTANCE_ID, SUBSCRIPTION_CLI_PRESETS,
    SubscriptionCliStatus, experimental_subscription_auth_enabled, load_openai_siwc_session,
};
use gpui_kit::{
    ClipboardItem, Div, FontWeight, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, UiNotification};
use crate::subscription_auth_flow::SiwcFlowStatus;
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::turn_runtime::read_recover;
use crate::ui::tokens::{CalloutTone, GestuRadius, callout_shell, recessed_well};

use super::SettingsInputs;
use super::components::{
    BadgeTone, action_pill_icon, chip_pill, settings_card_with, status_badge, toggle_row,
};
use super::search::card_ids;

const OPENAI_SIWC_MODEL_CHIPS: &[&str] = &["gpt-5.4", "gpt-5.4-mini", "o3"];

pub(super) fn render(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let enabled = experimental_subscription_auth_enabled(&ctrl.settings);
    let total_privacy = ctrl.settings.total_privacy_mode();
    let line = hairline(palette);

    // Kick off a single background CLI probe the first time the panel renders while enabled.
    let cli_snapshot = read_recover(&ctrl.exp_auth.cli_statuses).clone();
    let cli_probing = ctrl.exp_auth.cli_probing.load(Ordering::Acquire);
    if enabled && cli_snapshot.is_none() && !cli_probing {
        ctrl.probe_subscription_clis_async();
    }

    let siwc_status = read_recover(&ctrl.exp_auth.siwc_status).clone();
    let siwc_session = load_openai_siwc_session(&ctrl.settings);
    let configured_ids: Vec<String> = ctrl
        .settings
        .configured_service_instances()
        .into_iter()
        .map(|i| i.instance_id)
        .collect();
    let active_service_id = ctrl.settings.current_service_id();

    let c_toggle = ctrl.clone();

    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::DEV_EXPERIMENTAL_AUTH),
        |card| {
            let mut card = card
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_start()
                        .justify_between()
                        .gap(px(10.0))
                        .child(div().flex_1().min_w(px(240.0)).child(
                            super::components::card_header(
                                IconName::ShieldCheck,
                                "Experimental: Subscription Sign-Ins",
                                Some(
                                    "Connect existing ChatGPT, Claude, or Google AI subscriptions without static API keys.",
                                ),
                                palette,
                            ),
                        ))
                        .child(status_badge(
                            "EXPERIMENTAL",
                            Some(IconName::Sparkles),
                            BadgeTone::Warn,
                            palette,
                        )),
                )
                .child(toggle_row(
                    "dev-exp-sub-auth-toggle",
                    Some(IconName::Key),
                    "Enable Experimental Subscription Sign-Ins",
                    "Show signed-in subscription accounts and official CLI bridges in the Chat model picker.",
                    enabled,
                    palette,
                    move |_, cx| {
                        let next = !enabled;
                        c_toggle.set_experimental_subscription_auth_enabled(next);
                        if next {
                            c_toggle.probe_subscription_clis_async();
                        }
                        cx.refresh_windows();
                    },
                ));

            if !enabled {
                return card.child(
                    div()
                        .w_full()
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(
                            "Opt in above to sign in via OpenAI 'Sign in with ChatGPT' (OAuth PKCE) or connect official unmodified Claude Code, Codex CLI, and Gemini CLI subscriptions.",
                        ),
                );
            }

            if total_privacy {
                card = card.child(
                    callout_shell(CalloutTone::Error, palette)
                        .w_full()
                        .px(px(12.0))
                        .py(px(9.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(
                            IconName::ShieldAlert,
                            px(15.0),
                            argb_to_hsla(palette.error),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_error_container))
                                .child(
                                    "Total Privacy Mode is active — cloud subscription sign-ins, refreshes, and remote calls are blocked.",
                                ),
                        ),
                );
            }

            // Section A: OpenAI / ChatGPT Subscription (Official OAuth PKCE)
            card = card.child(render_openai_siwc_section(
                ctrl,
                palette,
                line,
                &siwc_status,
                siwc_session.as_ref(),
                &active_service_id,
                total_privacy,
            ));

            // Section B: Official Subscription CLI Bridges
            card = card.child(render_cli_bridges_section(
                ctrl,
                palette,
                line,
                cli_snapshot.as_deref(),
                cli_probing,
                &configured_ids,
                &active_service_id,
            ));

            // Compliance & Security footnote
            card.child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .text_size(px(11.5))
                    .line_height(px(17.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(
                        "Security & ToS: OpenAI OAuth tokens are encrypted with Windows DPAPI and refresh automatically over loopback. CLI bridges run your official unmodified CLI binary directly — Gestu never reads, copies, or proxies another CLI's credentials.",
                    ),
            )
        },
    )
}

fn render_openai_siwc_section(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    flow_status: &SiwcFlowStatus,
    session: Option<&gestu_llm::subscription_auth::OpenAiSiwcSession>,
    active_service_id: &str,
    total_privacy: bool,
) -> Div {
    let badge = match flow_status {
        SiwcFlowStatus::WaitingForBrowser { .. } => status_badge(
            "Waiting for browser…",
            Some(IconName::LoaderCircle),
            BadgeTone::Info,
            palette,
        ),
        SiwcFlowStatus::Exchanging => status_badge(
            "Completing sign-in…",
            Some(IconName::LoaderCircle),
            BadgeTone::Info,
            palette,
        ),
        SiwcFlowStatus::Refreshing => status_badge(
            "Refreshing token…",
            Some(IconName::LoaderCircle),
            BadgeTone::Info,
            palette,
        ),
        _ => match session {
            Some(s) => status_badge(
                format!("Signed in · {}", s.display_identity()),
                Some(IconName::CircleCheck),
                BadgeTone::Ok,
                palette,
            ),
            None => status_badge("Not signed in", None, BadgeTone::Neutral, palette),
        },
    };

    let is_waiting = matches!(
        flow_status,
        SiwcFlowStatus::WaitingForBrowser { .. } | SiwcFlowStatus::Exchanging
    );
    let is_active = active_service_id == OPENAI_SIWC_INSTANCE_ID;
    let current_model = {
        let m = ctrl
            .settings
            .instance_effective_model_id(OPENAI_SIWC_INSTANCE_ID);
        if m.is_empty() {
            OPENAI_SIWC_DEFAULT_MODEL.to_string()
        } else {
            m
        }
    };

    let detail_line = session.map(|s| {
        let now_ms = Utc::now().timestamp_millis();
        let rem_secs = (s.expires_at_ms - now_ms) / 1000;
        let expiry = if rem_secs <= 120 {
            "auto-refreshes on next turn".to_string()
        } else if rem_secs < 3600 {
            format!("token valid ~{}m", (rem_secs / 60).max(1))
        } else {
            format!("token valid ~{}h", rem_secs / 3600)
        };
        let plan = s
            .plan_type
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(|p| format!("Plan: {} · ", p.to_uppercase()))
            .unwrap_or_default();
        format!("{plan}{expiry} · Client: {}", s.client_id)
    });

    let c_signin = ctrl.clone();
    let c_reconnect = ctrl.clone();
    let c_cancel = ctrl.clone();
    let c_refresh = ctrl.clone();
    let c_signout = ctrl.clone();
    let c_activate = ctrl.clone();

    div()
        .w_full()
        .p(px(14.0))
        .rounded(px(GestuRadius::CHIP))
        .border_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child("OpenAI / ChatGPT Subscription (OAuth PKCE)"),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .line_height(px(17.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(
                                    "Official 'Sign in with ChatGPT' for eligible Plus, Pro, or Team plans. Uses OpenAI Responses API with all native Gestu tools.",
                                ),
                        ),
                )
                .child(badge),
        )
        .when_some(detail_line, |el, text| {
            el.child(
                div()
                    .text_size(px(11.5))
                    .font_family("JetBrains Mono")
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(text),
            )
        })
        .when(session.is_some(), |el| {
            el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("Model:"),
                    )
                    .children(OPENAI_SIWC_MODEL_CHIPS.iter().map(|&model| {
                        let c_m = ctrl.clone();
                        chip_pill(
                            format!("dev-siwc-model-{model}"),
                            model,
                            current_model.eq_ignore_ascii_case(model),
                            palette,
                            move |_, cx| {
                                c_m.settings
                                    .set_instance_model_id(OPENAI_SIWC_INSTANCE_ID, model);
                                cx.refresh_windows();
                            },
                        )
                    })),
            )
        })
        .when_some(
            match flow_status {
                SiwcFlowStatus::WaitingForBrowser { port } => Some((
                    format!(
                        "Complete sign-in in your browser. Waiting for local callback on http://127.0.0.1:{port}/auth/openai/callback..."
                    ),
                    false,
                )),
                SiwcFlowStatus::LastError(err) => Some((err.clone(), true)),
                SiwcFlowStatus::LastSuccess(msg) => Some((msg.clone(), false)),
                _ => None,
            },
            |el, (msg, is_err)| {
                el.child(
                    callout_shell(
                        if is_err {
                            CalloutTone::Error
                        } else {
                            CalloutTone::Info
                        },
                        palette,
                    )
                    .w_full()
                    .px(px(11.0))
                    .py(px(8.0))
                    .text_size(px(12.0))
                    .text_color(if is_err {
                        argb_to_hsla(palette.on_error_container)
                    } else {
                        argb_to_hsla(palette.on_background)
                    })
                    .child(msg),
                )
            },
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .when(is_waiting, |row| {
                    row.child(action_pill_icon(
                        "dev-siwc-cancel-btn",
                        Some(IconName::X),
                        "Cancel Sign-In",
                        false,
                        true,
                        palette,
                        move |_, cx| {
                            c_cancel.cancel_openai_siwc_signin();
                            cx.refresh_windows();
                        },
                    ))
                })
                .when(!is_waiting && session.is_none(), |row| {
                    row.child(action_pill_icon(
                        "dev-siwc-signin-btn",
                        Some(IconName::ExternalLink),
                        if total_privacy {
                            "Blocked by Total Privacy"
                        } else {
                            "Sign in with ChatGPT"
                        },
                        !total_privacy,
                        false,
                        palette,
                        move |_, cx| {
                            c_signin.start_openai_siwc_signin();
                            cx.refresh_windows();
                        },
                    ))
                })
                .when(!is_waiting && session.is_some(), |row| {
                    row.when(!is_active, |r| {
                        r.child(action_pill_icon(
                            "dev-siwc-use-btn",
                            Some(IconName::Play),
                            "Use in Chat",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                c_activate.select_service_instance(OPENAI_SIWC_INSTANCE_ID);
                                cx.refresh_windows();
                            },
                        ))
                    })
                    .when(is_active, |r| {
                        r.child(status_badge(
                            "Active in Chat",
                            Some(IconName::Check),
                            BadgeTone::Primary,
                            palette,
                        ))
                    })
                    .child(action_pill_icon(
                        "dev-siwc-refresh-btn",
                        Some(IconName::RefreshCw),
                        "Refresh Token",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            c_refresh.refresh_openai_siwc_now();
                            cx.refresh_windows();
                        },
                    ))
                    .child(action_pill_icon(
                        "dev-siwc-reconnect-btn",
                        Some(IconName::ExternalLink),
                        "Reconnect",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            c_reconnect.start_openai_siwc_signin();
                            cx.refresh_windows();
                        },
                    ))
                    .child(action_pill_icon(
                        "dev-siwc-signout-btn",
                        Some(IconName::Trash),
                        "Sign Out",
                        false,
                        true,
                        palette,
                        move |_, cx| {
                            c_signout.sign_out_openai_siwc();
                            cx.refresh_windows();
                        },
                    ))
                }),
        )
}

fn render_cli_bridges_section(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    snapshot: Option<&[SubscriptionCliStatus]>,
    probing: bool,
    configured_ids: &[String],
    active_service_id: &str,
) -> Div {
    let c_rescan = ctrl.clone();

    div()
        .w_full()
        .p(px(14.0))
        .rounded(px(GestuRadius::CHIP))
        .border_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_start()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child("Official Subscription CLI Bridges"),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .line_height(px(17.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(
                                    "ToS-compliant bridges for Claude Pro/Max, ChatGPT Plus/Pro, and Google One AI Pro via each vendor's official CLI.",
                                ),
                        ),
                )
                .child(action_pill_icon(
                    "dev-sub-cli-rescan-btn",
                    Some(IconName::RefreshCw),
                    if probing { "Scanning…" } else { "Re-scan CLIs" },
                    false,
                    false,
                    palette,
                    move |_, cx| {
                        c_rescan.probe_subscription_clis_async();
                        cx.refresh_windows();
                    },
                )),
        )
        .children(SUBSCRIPTION_CLI_PRESETS.iter().map(|preset| {
            let status = snapshot.and_then(|list| list.iter().find(|s| s.preset.id == preset.id));
            let installed = status.and_then(|s| s.installed_path.as_ref());
            let is_installed = installed.is_some();
            let auth_ok = status.is_some_and(|s| s.auth_marker_present);
            let is_configured = configured_ids.iter().any(|id| id == preset.instance_id);
            let is_active = active_service_id == preset.instance_id;

            let badge = if snapshot.is_none() {
                status_badge("Scanning…", Some(IconName::LoaderCircle), BadgeTone::Neutral, palette)
            } else if installed.is_some() && auth_ok {
                status_badge(
                    "Installed · Auth detected",
                    Some(IconName::CircleCheck),
                    BadgeTone::Ok,
                    palette,
                )
            } else if installed.is_some() {
                status_badge(
                    "Installed · Sign in",
                    Some(IconName::TriangleAlert),
                    BadgeTone::Warn,
                    palette,
                )
            } else {
                status_badge("Not installed", None, BadgeTone::Neutral, palette)
            };

            let mono_sub = if let Some(path) = installed {
                format!("{}  ·  {}", path.display(), preset.command_template)
            } else {
                format!("Install: {}", preset.install_hint)
            };

            let preset_id = preset.id;
            let install_hint = preset.install_hint;
            let display_name = preset.display_name;
            let instance_id = preset.instance_id;
            let c_add = ctrl.clone();
            let c_use = ctrl.clone();
            let c_rem = ctrl.clone();
            let c_login = ctrl.clone();
            let c_copy = ctrl.clone();

            recessed_well(palette)
                .w_full()
                .p(px(10.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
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
                                .flex_1()
                                .min_w(px(200.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(format!(
                                            "{} — {}",
                                            preset.display_name, preset.subscription_label
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .font_family("JetBrains Mono")
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(mono_sub),
                                ),
                        )
                        .child(badge),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .when(!is_configured, |row| {
                            row.child(action_pill_icon(
                                SharedString::from(format!("dev-cli-add-{preset_id}")),
                                Some(IconName::Plus),
                                "Add to Chat",
                                is_installed,
                                false,
                                palette,
                                move |_, cx| {
                                    c_add.enable_subscription_cli_preset(preset_id, is_installed);
                                    cx.refresh_windows();
                                },
                            ))
                        })
                        .when(is_configured && !is_active, |row| {
                            row.child(action_pill_icon(
                                SharedString::from(format!("dev-cli-use-{preset_id}")),
                                Some(IconName::Play),
                                "Use in Chat",
                                true,
                                false,
                                palette,
                                move |_, cx| {
                                    c_use.select_service_instance(instance_id);
                                    cx.refresh_windows();
                                },
                            ))
                        })
                        .when(is_configured && is_active, |row| {
                            row.child(status_badge(
                                "Active in Chat",
                                Some(IconName::Check),
                                BadgeTone::Primary,
                                palette,
                            ))
                        })
                        .child(action_pill_icon(
                            SharedString::from(format!("dev-cli-login-{preset_id}")),
                            Some(IconName::Terminal),
                            if installed.is_some() {
                                format!("Run `{}`", preset.login_command)
                            } else {
                                "Open Install Terminal".to_string()
                            },
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                c_login.launch_subscription_cli_login(preset_id);
                                cx.refresh_windows();
                            },
                        ))
                        .when(installed.is_none(), |row| {
                            row.child(action_pill_icon(
                                SharedString::from(format!("dev-cli-copy-{preset_id}")),
                                Some(IconName::Copy),
                                "Copy Install Cmd",
                                false,
                                false,
                                palette,
                                move |_, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        install_hint.to_string(),
                                    ));
                                    let _ = c_copy.ui_tx.send(UiNotification::StatusMessage(
                                        format!("Copied {display_name} install command to clipboard."),
                                    ));
                                    cx.refresh_windows();
                                },
                            ))
                        })
                        .when(is_configured, |row| {
                            row.child(action_pill_icon(
                                SharedString::from(format!("dev-cli-rem-{preset_id}")),
                                Some(IconName::Trash),
                                "Remove",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    c_rem.disable_subscription_cli_preset(preset_id);
                                    cx.refresh_windows();
                                },
                            ))
                        }),
                )
        }))
}

#[cfg(test)]
mod tests {
    use crate::state::SettingsSection;
    use crate::ui::settings::search::{card_ids, section_matches_query, static_search_entries};

    #[test]
    fn settings_search_indexes_experimental_subscription_signins_in_developer() {
        let entries = static_search_entries();
        let entry = entries
            .iter()
            .find(|e| e.card_id == card_ids::DEV_EXPERIMENTAL_AUTH)
            .expect("experimental subscription auth search entry present");
        assert_eq!(entry.section, SettingsSection::Developer);
        for q in [
            "experimental",
            "chatgpt",
            "codex",
            "claude",
            "gemini",
            "oauth",
            "subscription",
        ] {
            assert!(
                section_matches_query(SettingsSection::Developer, "Developer & Diagnostics", q),
                "query `{q}` should match Developer & Diagnostics"
            );
        }
    }
}
