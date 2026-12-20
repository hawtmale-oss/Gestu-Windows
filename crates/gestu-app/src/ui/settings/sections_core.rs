//! Settings Sections: General, Theme & Canvas, Agent/Soul/Memory, and Voice & Audio.

use crate::turn_runtime::{read_recover, write_recover};
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};

use gestu_storage::import_export::{ImportSection, export_to_json, merge_from_json};
use gestu_storage::memory::{DailyMemoryLogStore, MemoryConsentQueueStore};
use gestu_storage::models::{CanvasBackground, ThemeMode};
use gestu_storage::settings::DEFAULT_SOUL;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::{
    App, Div, FontWeight, ParentElement, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline, parse_hex_argb};
use crate::ui::tokens::{GestuRadius, GestuSemantics, page_header, pill_switch};

use super::backup_crypto::{decrypt_backup_bytes, encrypt_backup_gss1, encrypt_portable_backup};
use super::components::{
    BadgeTone, DropdownOption, action_pill, action_pill_icon, card_header, chip_pill, field_label,
    settings_card_with, settings_dropdown, settings_slider, slider_drag_state, status_badge,
    themed_input_box, themed_textarea_box, toggle_row,
};
use super::rail::section_meta;
use super::search::card_ids;
use super::theme_picker::render_theme_gallery;
use super::{SettingsInputs, strip_explorer_quotes};

/// Toggle the shared Settings dropdown slot: opening this dropdown closes any
/// other; clicking its button again closes it.
fn dropdown_toggle(
    slot: Arc<RwLock<Option<&'static str>>>,
    id: &'static str,
) -> impl Fn(&mut Window, &mut App) + 'static {
    move |_, cx| {
        {
            let mut current = write_recover(&slot);
            *current = if *current == Some(id) { None } else { Some(id) };
        }
        cx.refresh_windows();
    }
}

fn close_dropdown(slot: &Arc<RwLock<Option<&'static str>>>) {
    *write_recover(slot) = None;
}

/// Voice speed/pitch value label, e.g. `1.0x`, `1.25x`, `0.75x` — the former
/// chip labels' numeric core without their preset annotations.
fn format_multiplier(v: f32) -> String {
    let raw = format!("{v:.2}");
    let trimmed = raw.trim_end_matches('0');
    let base = if trimmed.ends_with('.') {
        format!("{trimmed}0")
    } else {
        trimmed.to_string()
    };
    format!("{base}x")
}

fn format_decimal(v: f32) -> String {
    format!("{v:.2}")
}

// ============================================================================
// 1. GENERAL (Shared Folders, Privacy & Display, Full Access, Startup & .gss1 Backup)
// ============================================================================

pub fn render_general(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::General);
    let folders = ctrl.settings.shared_folders();
    let total_privacy = ctrl.settings.total_privacy_mode();
    let show_thinking = ctrl.settings.show_thinking_in_chat();
    let show_tools = ctrl.settings.show_tool_runs_in_chat();
    let show_stats = ctrl.settings.show_response_stats_in_chat();
    let dry_run = ctrl.settings.dry_run_mode();
    let full_access = ctrl.is_full_access_effective();
    let autostart = ctrl.is_auto_start_enabled();
    let selected_backup = read_recover(&inputs.backup_sections).clone();
    let line = hairline(palette);
    let sem = GestuSemantics::for_palette(palette);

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

    let c_exp_gss1 = ctrl.clone();
    let c_imp_gss1 = ctrl.clone();
    let c_exp_json = ctrl.clone();
    let c_imp_json = ctrl.clone();
    let sec_exp_gss1 = inputs.backup_sections.clone();
    let sec_imp_gss1 = inputs.backup_sections.clone();
    let sec_exp_json = inputs.backup_sections.clone();
    let sec_imp_json = inputs.backup_sections.clone();
    let pass_exp = inputs.backup_passphrase.clone();
    let pass_imp = inputs.backup_passphrase.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        // Shared Folders Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::GENERAL_FOLDERS),
            |card| {
                card.child(card_header(
                    IconName::FolderOpen,
                    "Shared Folders",
                    Some("Folders Gestu may work in. Primary is the default."),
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
                        .rounded(px(GestuRadius::CONTROL))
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
                                    e.child(status_badge(
                                        "Primary",
                                        Some(IconName::Star),
                                        BadgeTone::Primary,
                                        palette,
                                    ))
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
                                .gap(px(8.0))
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
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                                .child(if read_only { "Read-Only" } else { "Read/Write" }),
                                        )
                                        .child(pill_switch(
                                            format!("sf-ro-{i}"),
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
                                        )),
                                )
                                .child(action_pill_icon(
                                    format!("sf-rem-{i}"),
                                    Some(IconName::Trash),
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
                        .child(action_pill_icon(
                            "pick-shared-folder-btn",
                            Some(IconName::FolderPlus),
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
                )
            },
        ))
        // Privacy & Chat Display Card (real pill switches!)
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::GENERAL_PRIVACY),
            |card| {
                card.child(card_header(
                    IconName::ShieldCheck,
                    "Privacy & Chat Display",
                    Some("Privacy, thinking, tool ribbons & dry-run"),
                    palette,
                ))
                .child(super::components::targeted_toggle_row(
                    inputs.is_highlighted("gen-total-privacy"),
                    "gen-total-privacy",
                    Some(IconName::Lock),
                    "Total Privacy Mode",
                    "Hard-blocks cloud LLM requests, web search/fetch, update checks, and remote HTTP MCP. Local models & stdio MCP stay active.",
                    total_privacy,
                    palette,
                    move |_, cx| {
                        c_priv.toggle_total_privacy();
                        cx.refresh_windows();
                    },
                ))
                .child(super::components::targeted_toggle_row(
                    inputs.is_highlighted("gen-show-thinking"),
                    "gen-show-thinking",
                    Some(IconName::Brain),
                    "Show Thinking in Chat",
                    "Display collapsible reasoning blocks above assistant answers.",
                    show_thinking,
                    palette,
                    move |_, cx| {
                        c_think.settings.set_show_thinking_in_chat(!show_thinking);
                        cx.refresh_windows();
                    },
                ))
                .child(super::components::targeted_toggle_row(
                    inputs.is_highlighted("gen-show-tools"),
                    "gen-show-tools",
                    Some(IconName::Wrench),
                    "Show Tool Runs in Chat",
                    "Display expandable tool activity ribbons for file, shell, web, and MCP calls.",
                    show_tools,
                    palette,
                    move |_, cx| {
                        c_tools.settings.set_show_tool_runs_in_chat(!show_tools);
                        cx.refresh_windows();
                    },
                ))
                .child(toggle_row(
                    "gen-show-stats",
                    Some(IconName::Gauge),
                    "Show Response Stats in Chat",
                    "Show compact token count, speed (tok/s), and estimated cost beneath replies.",
                    show_stats,
                    palette,
                    move |_, cx| {
                        c_stats.settings.set_show_response_stats_in_chat(!show_stats);
                        cx.refresh_windows();
                    },
                ))
                .child(super::components::targeted_toggle_row(
                    inputs.is_highlighted("gen-dry-run"),
                    "gen-dry-run",
                    Some(IconName::Eye),
                    "Dry-Run Mode",
                    "Simulate file writes and side-effecting tool actions without modifying disk.",
                    dry_run,
                    palette,
                    move |_, cx| {
                        c_dry.toggle_dry_run();
                        cx.refresh_windows();
                    },
                ))
            },
        ))
        // Full Access Mode Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::GENERAL_FULL_ACCESS),
            |card| {
                card.child(card_header(
                    IconName::TriangleAlert,
                    "Full Access Mode",
                    Some("Skips permission prompts. Use with care."),
                    palette,
                ))
                .child(super::components::targeted_toggle_row(
                    inputs.is_highlighted("gen-full-access-toggle"),
                    "gen-full-access-toggle",
                    None,
                    if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::FullAccessMode) {
                        "Autonomous Execution Without Confirmation · Pro"
                    } else {
                        "Autonomous Execution Without Confirmation"
                    },
                    if full_access {
                        "Full Access can skip prompts for file changes, desktop actions and email. Background PowerShell still requires separate permission in Tools."
                    } else if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::FullAccessMode) {
                        "Full-Access Mode (Turbo) requires Gestu Pro. Activate a licence or upgrade in Settings → Account."
                    } else {
                        "Recommended OFF for day-to-day work. Turn on only when you explicitly want autonomous execution."
                    },
                    full_access,
                    palette,
                    move |_, cx| {
                        let next = !full_access;
                        if next && c_full.is_feature_locked(gestu_llm::pro::ProFeature::FullAccessMode) {
                            c_full.notify_feature_locked(gestu_llm::pro::ProFeature::FullAccessMode);
                        } else {
                            c_full.settings.set_full_access_mode(next);
                        }
                        cx.refresh_windows();
                    },
                ))
                .child({
                    let mem_master = ctrl.settings.is_memory_enabled();
                    let mem_writes = ctrl.settings.is_memory_writes_enabled();
                    let c_mw = ctrl.clone();
                    toggle_row(
                        "gen-memory-writes-toggle",
                        Some(IconName::Bookmark),
                        "Create New Memories",
                        if !mem_master {
                            "Persistent Memory is disabled in Agent settings."
                        } else if mem_writes {
                            "Allow Gestu to save, update, log, or forget memories during turns. Turn off in Turbo / Full Access mode to keep existing memories read-only."
                        } else {
                            "Paused — existing memories remain readable, but Gestu will not create or modify memories (even in Turbo / Full Access mode)."
                        },
                        mem_writes,
                        palette,
                        move |_, cx| {
                            if !mem_master {
                                c_mw.settings.set_memory_enabled(true);
                                c_mw.settings.set_memory_writes_enabled(true);
                            } else {
                                c_mw.settings.set_memory_writes_enabled(!mem_writes);
                            }
                            cx.refresh_windows();
                        },
                    )
                })
                .child({
                    let current_sb = ctrl.settings.shell_sandbox_mode();
                    let sb_opts: &[(&str, &str)] = &[
                        ("auto", "Auto (AppContainer)"),
                        ("workspace_write", "Workspace-Write (No Net)"),
                        ("read_only", "Read-Only (Low-IL)"),
                        ("off", "Off"),
                    ];
                    let mut row = div().flex().flex_row().flex_wrap().gap(px(6.0));
                    for &(id, label) in sb_opts {
                        let active = current_sb == id;
                        let c_sb = ctrl.clone();
                        row = row.child(chip_pill(
                            format!("gen-shell-sb-{id}"),
                            label,
                            active,
                            palette,
                            move |_, cx| {
                                c_sb.settings.set_shell_sandbox_mode(id);
                                cx.refresh_windows();
                            },
                        ));
                    }
                    div()
                        .w_full()
                        .pt(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(field_label("Windows Kernel Shell Sandbox", palette))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("AppContainer confines shell writes to the active workspace and blocks outbound sockets in the Windows kernel; Read-Only enforces Low Integrity across the host."),
                        )
                        .child(row)
                })
                .when(full_access, |el| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(9.0))
                            .rounded(px(GestuRadius::CONTROL))
                            .border_1()
                            .border_color(argb_alpha(palette.error, 0.55))
                            .bg(argb_to_hsla(palette.error_container))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon(
                                IconName::ShieldAlert,
                                px(16.0),
                                argb_to_hsla(palette.on_error_container),
                            ))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(argb_to_hsla(palette.on_error_container))
                                    .child("All destructive confirmation gates are currently bypassed."),
                            ),
                    )
                })
            },
        ))
        // System Startup & Encrypted .gss1 / Selective Backup Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::GENERAL_BACKUP),
            |card| {
                card.child(card_header(
                    IconName::Archive,
                    "System & Selective Backup / Import",
                    Some("Startup & encrypted backup export/import"),
                    palette,
                ))
                .child(super::components::targeted_toggle_row(
                    inputs.is_highlighted("gen-autostart"),
                    "gen-autostart",
                    Some(IconName::Play),
                    "Start with Windows",
                    "Automatically launch Gestu when you sign in to Windows.",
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
                ))
                .child(field_label("Merge keeps existing settings and chats. New tasks and MCP servers stay inactive.", palette))
                .child(field_label("Sections to export or merge", palette))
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
                                    let mut g = write_recover(&slot);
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
                // Encrypted .gss1 Backup Controls
                .child(
                    div()
                        .w_full()
                        .p(px(12.0))
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .border_color(argb_alpha(palette.primary, 0.30))
                        .bg(argb_to_hsla(palette.surface_container))
                        .flex()
                        .flex_col()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(icon(
                                            IconName::Lock,
                                            px(15.0),
                                            argb_to_hsla(palette.primary),
                                        ))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child("Encrypted backup · Android & Windows"),
                                        ),
                                )
                                .child(status_badge(
                                    "AES-256-GCM · PBKDF2",
                                    None,
                                    BadgeTone::Ok,
                                    palette,
                                )),
                        )
                        .child(themed_input_box(
                            palette,
                            Input::new(&inputs.backup_passphrase).mask_toggle(),
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(action_pill_icon(
                                    "gen-export-gss1",
                                    Some(if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::SettingsExport) {
                                        IconName::Lock
                                    } else {
                                        IconName::Download
                                    }),
                                    if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::SettingsExport) {
                                        "Export Encrypted · Pro"
                                    } else {
                                        "Export Encrypted"
                                    },
                                    true,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        if c_exp_gss1.is_feature_locked(gestu_llm::pro::ProFeature::SettingsExport) {
                                            c_exp_gss1.notify_feature_locked(gestu_llm::pro::ProFeature::SettingsExport);
                                            cx.refresh_windows();
                                            return;
                                        }
                                        let secs = read_recover(&sec_exp_gss1).clone();
                                        if secs.is_empty() {
                                            let _ = c_exp_gss1.ui_tx.send(
                                                UiNotification::StatusMessage(
                                                    "Select at least one section to export.".into(),
                                                ),
                                            );
                                            return;
                                        }
                                        let pass = pass_exp.read(cx).value().to_string();
                                        if pass.is_empty() {
                                            let _ = c_exp_gss1.ui_tx.send(
                                                UiNotification::StatusMessage(
                                                    "Enter a passphrase before exporting an encrypted backup.".into(),
                                                ),
                                            );
                                            return;
                                        }
                                        let c_bg = c_exp_gss1.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || {
                                                rfd::FileDialog::new()
                                                     .add_filter("Android & Windows", &["json"])
                                                    .add_filter("Windows (legacy)", &["gss1"])
                                                    .set_file_name("gestu-backup.json")
                                                    .save_file()
                                            },
                                            move |path, _| {
                                                let _ = c_bg.ui_tx.send(
                                                    UiNotification::StatusMessage(
                                                        "Encrypting backup...".into(),
                                                    ),
                                                );
                                                let c_io = c_bg.clone();
                                                c_bg.runtime.spawn_blocking(move || {
                                                    let msg = match export_to_json(
                                                        &c_io.settings,
                                                        Some(c_io.conversations_db.as_ref()),
                                                        &secs,
                                                    )
                                                    .map_err(|e| e.to_string())
                                                    .and_then(|json| {
                                                        serde_json::to_vec(&json)
                                                            .map_err(|e| e.to_string())
                                                    })
                                                    .and_then(|bytes| {
                                                        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("gss1")) {
                                                            encrypt_backup_gss1(&bytes, &pass)
                                                        } else {
                                                            encrypt_portable_backup(&bytes, &pass)
                                                        }
                                                    })
                                                    .and_then(|sealed| {
                                                        std::fs::write(&path, sealed)
                                                            .map_err(|e| e.to_string())
                                                    }) {
                                                        Ok(()) => format!(
                                                            "Exported {} encrypted section(s) to {}",
                                                            secs.len(),
                                                            path.display()
                                                        ),
                                                        Err(e) => {
                                                            format!("Encrypted export failed: {e}")
                                                        }
                                                    };
                                                    let _ = c_io
                                                        .ui_tx
                                                        .send(UiNotification::StatusMessage(msg));
                                                    let _ = c_io.ui_tx.send(UiNotification::Refresh);
                                                });
                                            },
                                        );
                                    },
                                ))
                                .child(action_pill_icon(
                                    "gen-import-gss1",
                                    Some(IconName::Upload),
                                    "Merge Encrypted",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        let secs = read_recover(&sec_imp_gss1).clone();
                                        if secs.is_empty() {
                                            let _ = c_imp_gss1.ui_tx.send(
                                                UiNotification::StatusMessage(
                                                    "Select at least one section to import.".into(),
                                                ),
                                            );
                                            return;
                                        }
                                        let pass = pass_imp.read(cx).value().to_string();
                                        if pass.is_empty() {
                                            let _ = c_imp_gss1.ui_tx.send(
                                                UiNotification::StatusMessage(
                                                    "Enter the backup passphrase before merging.".into(),
                                                ),
                                            );
                                            return;
                                        }
                                        let c_bg = c_imp_gss1.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || {
                                                rfd::FileDialog::new()
                                                    .add_filter(
                                                        "Gestu Encrypted Backup",
                                                        &["gss1", "json"],
                                                    )
                                                    .pick_file()
                                            },
                                            move |path, _| {
                                                let _ = c_bg.ui_tx.send(
                                                    UiNotification::StatusMessage(
                                                        "Decrypting and importing backup...".into(),
                                                    ),
                                                );
                                                let c_io = c_bg.clone();
                                                c_bg.runtime.spawn_blocking(move || {
                                                    let msg = match std::fs::read(&path)
                                                        .map_err(|e| e.to_string())
                                                        .and_then(|raw| {
                                                            decrypt_backup_bytes(&raw, &pass)
                                                        })
                                                        .and_then(|plain| {
                                                            serde_json::from_slice::<serde_json::Value>(
                                                                &plain,
                                                            )
                                                            .map_err(|e| e.to_string())
                                                        })
                                                        .and_then(|val| {
                                                            merge_from_json(
                                                                &c_io.settings,
                                                                Some(c_io.conversations_db.as_ref()),
                                                                &val,
                                                                &secs,
                                                            )
                                                            .map_err(|e| e.to_string())
                                                        }) {
                                                        Ok(applied) => {
                                                            let _ = c_io
                                                                .ui_tx
                                                                .send(UiNotification::ThemeChanged);
                                                            format!(
                                                                "Decrypted & merged {applied} section(s) from {}",
                                                                path.display()
                                                            )
                                                        }
                                                        Err(e) => {
                                                            format!("Encrypted import failed: {e}")
                                                        }
                                                    };
                                                    let _ = c_io
                                                        .ui_tx
                                                        .send(UiNotification::StatusMessage(msg));
                                                    let _ = c_io.ui_tx.send(UiNotification::Refresh);
                                                });
                                            },
                                        );
                                    },
                                )),
                        ),
                )
                // Plaintext JSON Export / Import (with clear warning & off-UI-thread I/O)
                .child(
                    div()
                        .w_full()
                        .px(px(12.0))
                        .py(px(10.0))
                        .rounded(px(GestuRadius::CONTROL))
                        .border_1()
                        .border_color(argb_alpha(sem.status_warn, 0.35))
                        .bg(argb_alpha(sem.status_warn_container, 0.65))
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(7.0))
                                .child(icon(
                                    IconName::TriangleAlert,
                                    px(14.0),
                                    argb_to_hsla(sem.on_status_warn_container),
                                ))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(argb_to_hsla(sem.on_status_warn_container))
                                        .child("Plaintext JSON may expose API keys, email passwords and chats. Prefer encrypted backups."),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(px(8.0))
                                .child(action_pill(
                                    "gen-export-json",
                                    if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::SettingsExport) {
                                        "Export Plaintext JSON · Pro"
                                    } else {
                                        "Export Plaintext JSON..."
                                    },
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        if c_exp_json.is_feature_locked(gestu_llm::pro::ProFeature::SettingsExport) {
                                            c_exp_json.notify_feature_locked(gestu_llm::pro::ProFeature::SettingsExport);
                                            cx.refresh_windows();
                                            return;
                                        }
                                        let secs = read_recover(&sec_exp_json).clone();
                                        if secs.is_empty() {
                                            let _ = c_exp_json.ui_tx.send(
                                                UiNotification::StatusMessage(
                                                    "Select at least one section to export.".into(),
                                                ),
                                            );
                                            return;
                                        }
                                        let c_bg = c_exp_json.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || {
                                                rfd::FileDialog::new()
                                                    .set_file_name("gestu-backup.json")
                                                    .save_file()
                                            },
                                            move |path, _| {
                                                let c_io = c_bg.clone();
                                                c_bg.runtime.spawn_blocking(move || {
                                                    let msg = match export_to_json(
                                                        &c_io.settings,
                                                        Some(c_io.conversations_db.as_ref()),
                                                        &secs,
                                                    )
                                                    .map_err(|e| e.to_string())
                                                    .and_then(|json| {
                                                        serde_json::to_string_pretty(&json)
                                                            .map_err(|e| e.to_string())
                                                    })
                                                    .and_then(|pretty| {
                                                        std::fs::write(&path, pretty)
                                                            .map_err(|e| e.to_string())
                                                    }) {
                                                        Ok(()) => format!(
                                                            "Exported {} section(s) to {}",
                                                            secs.len(),
                                                            path.display()
                                                        ),
                                                        Err(e) => format!("Export failed: {e}"),
                                                    };
                                                    let _ = c_io
                                                        .ui_tx
                                                        .send(UiNotification::StatusMessage(msg));
                                                    let _ = c_io.ui_tx.send(UiNotification::Refresh);
                                                });
                                            },
                                        );
                                    },
                                ))
                                .child(action_pill(
                                    "gen-import-json",
                                    "Merge Plaintext JSON...",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        let secs = read_recover(&sec_imp_json).clone();
                                        if secs.is_empty() {
                                            let _ = c_imp_json.ui_tx.send(
                                                UiNotification::StatusMessage(
                                                    "Select at least one section to import.".into(),
                                                ),
                                            );
                                            return;
                                        }
                                        let c_bg = c_imp_json.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || {
                                                rfd::FileDialog::new()
                                                    .add_filter("JSON Backup", &["json"])
                                                    .pick_file()
                                            },
                                            move |path, _| {
                                                let c_io = c_bg.clone();
                                                c_bg.runtime.spawn_blocking(move || {
                                                    let msg = match std::fs::read_to_string(&path)
                                                        .map_err(|e| e.to_string())
                                                        .and_then(|raw| {
                                                            serde_json::from_str::<serde_json::Value>(
                                                                &raw,
                                                            )
                                                            .map_err(|e| e.to_string())
                                                        })
                                                        .and_then(|val| {
                                                            merge_from_json(
                                                                &c_io.settings,
                                                                Some(c_io.conversations_db.as_ref()),
                                                                &val,
                                                                &secs,
                                                            )
                                                            .map_err(|e| e.to_string())
                                                        }) {
                                                        Ok(applied) => {
                                                            let _ = c_io
                                                                .ui_tx
                                                                .send(UiNotification::ThemeChanged);
                                                            format!(
                                                                "Merged {applied} section(s) from {}",
                                                                path.display()
                                                            )
                                                        }
                                                        Err(e) => format!("Import failed: {e}"),
                                                    };
                                                    let _ = c_io
                                                        .ui_tx
                                                        .send(UiNotification::StatusMessage(msg));
                                                    let _ = c_io.ui_tx.send(UiNotification::Refresh);
                                                });
                                            },
                                        );
                                    },
                                )),
                        ),
                )
            },
        ))
}

// ============================================================================
// 2. THEME & CANVAS
// ============================================================================

pub fn render_theme(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::Theme);
    let cur_canvas = ctrl.settings.canvas_background();
    let cur_scale = ctrl.settings.ui_scale();

    let c_canvas_hex = ctrl.clone();
    let canvas_in = inputs.custom_canvas_hex.clone();
    let c_custom = ctrl.clone();
    let p_in = inputs.custom_primary.clone();
    let s_in = inputs.custom_secondary.clone();
    let b_in = inputs.custom_bg.clone();

    let p_swatch =
        parse_hex_argb(&ctrl.settings.custom_theme_primary_hex()).unwrap_or(palette.primary);
    let s_swatch =
        parse_hex_argb(&ctrl.settings.custom_theme_secondary_hex()).unwrap_or(palette.secondary);
    let b_swatch =
        parse_hex_argb(&ctrl.settings.custom_theme_background_hex()).unwrap_or(palette.background);

    let scale_presets: &[(f32, &str)] = &[
        (0.85, "85%"),
        (0.95, "95%"),
        (1.0, "100%"),
        (1.10, "110%"),
        (1.25, "125%"),
    ];
    let scale_dropdown_open = *read_recover(&inputs.open_dropdown) == Some("ui-scale");
    let scale_current_label = scale_presets
        .iter()
        .find(|(scale, _)| (cur_scale - *scale).abs() < 0.03)
        .map(|(_, lbl)| (*lbl).to_string())
        .unwrap_or_else(|| format!("{:.0}%", cur_scale * 100.0));
    let scale_dropdown_slot = inputs.open_dropdown.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        // Visual 3-group Theme Gallery
        .child(render_theme_gallery(
            ctrl,
            palette,
            inputs.is_highlighted(card_ids::THEME_GALLERY),
        ))
        // UI Scale Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::THEME_SCALE),
            |card| {
                card.child(card_header(
                    IconName::SlidersHorizontal,
                    "UI Scale",
                    Some("Text size & interface density"),
                    palette,
                ))
                .child(settings_dropdown(
                    "ui-scale",
                    "UI Scale",
                    None,
                    scale_current_label,
                    scale_dropdown_open,
                    scale_presets
                        .iter()
                        .map(|(scale, lbl)| DropdownOption {
                            label: (*lbl).to_string(),
                            active: (cur_scale - *scale).abs() < 0.03,
                        })
                        .collect(),
                    palette,
                    dropdown_toggle(scale_dropdown_slot.clone(), "ui-scale"),
                    {
                        let c_sc = ctrl.clone();
                        let slot = scale_dropdown_slot.clone();
                        let presets: Vec<(f32, &'static str)> = scale_presets.to_vec();
                        Arc::new(move |i, _, cx| {
                            if let Some((scale, _)) = presets.get(i) {
                                c_sc.settings.set_ui_scale(*scale);
                                let _ = c_sc.ui_tx.send(UiNotification::ThemeChanged);
                            }
                            close_dropdown(&slot);
                            cx.refresh_windows();
                        })
                    },
                ))
            },
        ))
        // Canvas Background Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::THEME_CANVAS),
            |card| {
                card.child(card_header(
                    IconName::Layers,
                    "Canvas Background",
                    Some("Canvas color, or any custom hex"),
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
                        .child(div().w(px(160.0)).child(themed_input_box(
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
                )
            },
        ))
        // Custom Theme Colors Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::THEME_CUSTOM),
            |card| {
                card.child(card_header(
                    IconName::Palette,
                    "Custom Theme Colors",
                    Some("Custom theme colors as hex"),
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_end()
                        .gap(px(10.0))
                        .child(swatch_hex_field(
                            "Primary Hex",
                            p_swatch,
                            &inputs.custom_primary,
                            palette,
                        ))
                        .child(swatch_hex_field(
                            "Secondary Hex",
                            s_swatch,
                            &inputs.custom_secondary,
                            palette,
                        ))
                        .child(swatch_hex_field(
                            "Background Hex",
                            b_swatch,
                            &inputs.custom_bg,
                            palette,
                        ))
                        .child(action_pill(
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
                )
            },
        ))
}

fn swatch_hex_field(
    label: &str,
    swatch_argb: u32,
    entity: &gpui_kit::Entity<gpui_kit::component::input::InputState>,
    palette: &GestuPalette,
) -> Div {
    div()
        .w(px(150.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .w(px(12.0))
                        .h(px(12.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(swatch_argb))
                        .border_1()
                        .border_color(argb_alpha(palette.on_background, 0.25)),
                )
                .child(field_label(label, palette)),
        )
        .child(themed_input_box(palette, Input::new(entity)))
}

// ============================================================================
// 4. AGENT, SOUL & MEMORY (+ Heartbeat & Scheduled Tasks)
// ============================================================================

pub fn render_agent(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::Agent);
    let memories = ctrl.memory_store.get_all_memories();
    let evicted = ctrl.memory_store.get_evicted_memories();
    let mem_enabled = ctrl.settings.is_memory_enabled();
    let daily_entries = DailyMemoryLogStore::new(ctrl.settings.clone()).get_all();
    let daily_count = daily_entries.len();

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

    // Slider on_change closures (below) clone `hb` fresh from the store at
    // emit time, so toggling one heartbeat field preserves the others.
    let c_hb_int = ctrl.clone();
    let c_hb_start = ctrl.clone();
    let c_hb_end = ctrl.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        // Soul Editor Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::AGENT_SOUL),
            |card| {
                card.child(card_header(
                    IconName::Sparkles,
                    "System Soul & Persona",
                    Some("Persona & behavioral rules"),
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
                        .child(action_pill_icon(
                            "save-soul-btn",
                            Some(if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::CustomSystemPrompt) {
                                IconName::Lock
                            } else {
                                IconName::Save
                            }),
                            if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::CustomSystemPrompt) {
                                "Save Soul · Lite+"
                            } else {
                                "Save Soul"
                            },
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                if c_save_soul.is_feature_locked(gestu_llm::pro::ProFeature::CustomSystemPrompt) {
                                    c_save_soul.notify_feature_locked(gestu_llm::pro::ProFeature::CustomSystemPrompt);
                                    cx.refresh_windows();
                                    return;
                                }
                                let val = soul_save_in.read(cx).value().to_string();
                                c_save_soul.settings.set_soul_text(&val);
                                let _ = c_save_soul
                                    .ui_tx
                                    .send(UiNotification::StatusMessage("Soul saved".into()));
                                cx.refresh_windows();
                            },
                        ))
                        .child(action_pill_icon(
                            "reset-soul-btn",
                            Some(IconName::RotateCcw),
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
                )
            },
        ))
        .when_some(super::project_card::render(ctrl, palette), |el, cleanup| el.child(cleanup))
        // Memory Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::AGENT_MEMORY),
            |card| {
                card.child(card_header(
                    IconName::Brain,
                    "Persistent Memory & Daily Log",
                    Some("Long-term facts & daily logs"),
                    palette,
                ))
                .child(super::components::targeted_toggle_row(
                    inputs.is_highlighted("toggle-memory-enabled"),
                    "toggle-memory-enabled",
                    None,
                    "Memory & Consent Gate",
                    "Allow Gestu to remember long-term facts across chats (subject to your consent queue).",
                    mem_enabled,
                    palette,
                    move |_, cx| {
                        c_mem_en.settings.set_memory_enabled(!mem_enabled);
                        cx.refresh_windows();
                    },
                ))
                .child({
                    let mem_writes = ctrl.settings.is_memory_writes_enabled();
                    let c_mem_writes = ctrl.clone();
                    toggle_row(
                        "toggle-memory-writes-enabled",
                        Some(IconName::Bookmark),
                        "Create New Memories",
                        if !mem_enabled {
                            "Enable Memory above to allow reading or creating memories."
                        } else if mem_writes {
                            "Allow Gestu to create, update, log, reinforce, or forget memories. Toggle off to pause memory creation (especially useful in Turbo / Full Access mode)."
                        } else {
                            "Paused — existing memories remain readable in chat, but no new memories or daily log entries will be written."
                        },
                        mem_writes,
                        palette,
                        move |_, cx| {
                            if !mem_enabled {
                                c_mem_writes.settings.set_memory_enabled(true);
                                c_mem_writes.settings.set_memory_writes_enabled(true);
                            } else {
                                c_mem_writes.settings.set_memory_writes_enabled(!mem_writes);
                            }
                            cx.refresh_windows();
                        },
                    )
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(status_badge(
                            format!("Active: {} / 50", memories.len()),
                            None,
                            BadgeTone::Primary,
                            palette,
                        ))
                        .child(status_badge(
                            format!("Daily Log: {daily_count}"),
                            None,
                            BadgeTone::Secondary,
                            palette,
                        ))
                        .child(status_badge(
                            format!("Evicted: {}", evicted.len()),
                            None,
                            BadgeTone::Neutral,
                            palette,
                        ))
                        .child(status_badge(
                            format!("Pending Consent: {}", consent_queue.len()),
                            None,
                            if consent_queue.is_empty() {
                                BadgeTone::Neutral
                            } else {
                                BadgeTone::Warn
                            },
                            palette,
                        )),
                )
                .child(super::memory_panel::rows(ctrl, palette, inputs, memories, daily_entries))
            },
        ))
        // Heartbeat & Scheduled Tasks Card
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::AGENT_HEARTBEAT),
            |card| {
                card.child(card_header(
                    IconName::Clock,
                    "Heartbeat & Scheduled Tasks",
                    Some("Background check-ins & scheduled tasks"),
                    palette,
                ))
                .child(super::components::targeted_toggle_row(
                    inputs.is_highlighted("toggle-hb-btn"),
                    "toggle-hb-btn",
                    Some(IconName::Activity),
                    "Proactive Heartbeat",
                    "Periodically review commitments, tasks, and workspace status during active hours.",
                    hb.enabled,
                    palette,
                    move |_, cx| {
                        let mut next = hb_toggle_val.clone();
                        next.enabled = !next.enabled;
                        c_hb_toggle.heartbeat_store.set_config(&next);
                        cx.refresh_windows();
                    },
                ))
                .child(toggle_row(
                    "toggle-sched-btn",
                    Some(IconName::CalendarCheck),
                    "Scheduled Tasks Runner",
                    "Execute recurring cron and one-shot background automations.",
                    sched_enabled,
                    palette,
                    move |_, cx| {
                        c_sched.settings.set_scheduling_enabled(!sched_enabled);
                        cx.refresh_windows();
                    },
                ))
                .child(field_label(
                    if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::HeartbeatCustomization) {
                        "Heartbeat Interval (minutes · Free min 180m; faster requires Pro):"
                    } else {
                        "Heartbeat Interval (minutes):"
                    },
                    palette,
                ))
                .child(settings_slider(
                    "hb-interval",
                    if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::HeartbeatCustomization) {
                        (hb.interval_minutes.max(gestu_llm::pro::FREE_MIN_HEARTBEAT_INTERVAL_MINUTES as i32)) as f32
                    } else {
                        hb.interval_minutes as f32
                    },
                    if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::HeartbeatCustomization) {
                        gestu_llm::pro::FREE_MIN_HEARTBEAT_INTERVAL_MINUTES as f32
                    } else {
                        15.0
                    },
                    720.0,
                    15.0,
                    |v| format!("{} min", v.round() as i32),
                    palette,
                    slider_drag_state(&inputs.slider_drags, "hb-interval"),
                    Arc::new(move |v| {
                        let mut next = c_hb_int.heartbeat_store.config();
                        let requested = v.round() as i64;
                        let clamped = gestu_llm::pro::effective_heartbeat_interval_minutes(
                            requested,
                            &c_hb_int.settings,
                            chrono::Utc::now().timestamp_millis(),
                        );
                        next.interval_minutes = clamped as i32;
                        c_hb_int.heartbeat_store.set_config(&next);
                    }),
                ))
                .child(field_label(
                    &format!(
                        "Active Hours: {:02}:00 – {:02}:00",
                        hb.active_hours_start, hb.active_hours_end
                    ),
                    palette,
                ))
                .child(field_label("Start:", palette))
                .child(settings_slider(
                    "hb-active-start",
                    hb.active_hours_start as f32,
                    0.0,
                    23.0,
                    1.0,
                    |v| format!("{:02}:00", v.round() as i32),
                    palette,
                    slider_drag_state(&inputs.slider_drags, "hb-active-start"),
                    Arc::new(move |v| {
                        let mut next = c_hb_start.heartbeat_store.config();
                        next.active_hours_start = (v.round() as i32).clamp(0, 23);
                        c_hb_start.heartbeat_store.set_config(&next);
                    }),
                ))
                .child(field_label("End:", palette))
                .child(settings_slider(
                    "hb-active-end",
                    hb.active_hours_end as f32,
                    0.0,
                    23.0,
                    1.0,
                    |v| format!("{:02}:00", v.round() as i32),
                    palette,
                    slider_drag_state(&inputs.slider_drags, "hb-active-end"),
                    Arc::new(move |v| {
                        let mut next = c_hb_end.heartbeat_store.config();
                        next.active_hours_end = (v.round() as i32).clamp(0, 23);
                        c_hb_end.heartbeat_store.set_config(&next);
                    }),
                ))
                .child(field_label("Heartbeat Prompt:", palette))
                .child(themed_textarea_box(
                    palette,
                    Textarea::new(&inputs.heartbeat_prompt),
                ))
                .child(
                    div().flex().flex_row().child(action_pill_icon(
                        "save-hb-prompt-btn",
                        Some(if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::HeartbeatCustomization) {
                            IconName::Lock
                        } else {
                            IconName::Save
                        }),
                        if ctrl.is_feature_locked(gestu_llm::pro::ProFeature::HeartbeatCustomization) {
                            "Save Heartbeat Prompt · Pro"
                        } else {
                            "Save Heartbeat Prompt"
                        },
                        true,
                        false,
                        palette,
                        move |_, cx| {
                            if c_hb_prompt.is_feature_locked(gestu_llm::pro::ProFeature::HeartbeatCustomization) {
                                c_hb_prompt.notify_feature_locked(gestu_llm::pro::ProFeature::HeartbeatCustomization);
                                cx.refresh_windows();
                                return;
                            }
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
                        .rounded(px(GestuRadius::CONTROL))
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
                        .child(action_pill_icon(
                            format!("task-del-{}", t.id),
                            Some(IconName::Trash),
                            "Delete",
                            false,
                            true,
                            palette,
                            move |_, cx| {
                                c_del.task_store.remove_task(&tid);
                                cx.refresh_windows();
                            },
                        ))
                }))
            },
        ))
}

// ============================================================================
// 5. VOICE & AUDIO (Native Windows TTS + Dictation)
// ============================================================================

pub fn render_voice(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    use gestu_win::speech::{catalog, store};

    let meta = section_meta(SettingsSection::Voice);
    let read_aloud = ctrl.settings.read_replies_aloud();
    let cur_voice = ctrl.speech_voice();
    let ready = ctrl.speech_pack.ready.load(Ordering::Acquire);
    let installing = ctrl.speech_pack.installing.load(Ordering::Acquire);
    let percent = ctrl.speech_pack.percent.load(Ordering::Acquire);
    let active_sherpa = ctrl.active_sherpa_selection();
    let is_sherpa = active_sherpa.is_some();
    let active_voice_id = active_sherpa.map(|s| s.voice.id);
    let active_speaker_idx = active_sherpa.map(|s| s.speaker_index).unwrap_or(0);
    let live = ctrl.voice_mode();
    let private = ctrl.settings.total_privacy_mode();
    let cur_speed = ctrl.settings.tts_speed();
    let cur_pitch = ctrl.settings.tts_pitch();

    let installed_sherpa = store::installed_voices(&ctrl.data_dir);
    let sapi_voices = ctrl.list_tts_voices();

    // Dropdown entries: (display_label, storage_value, is_active)
    let mut voice_entries: Vec<(String, String, bool)> = Vec::new();
    voice_entries.push((
        "System Default".to_string(),
        String::new(),
        cur_voice.trim().is_empty(),
    ));
    for sv in &installed_sherpa {
        let sid = if active_voice_id == Some(sv.id) {
            active_speaker_idx
        } else {
            0
        };
        let label = if sv.is_multi_speaker() {
            format!(
                "{} ({}) · Sherpa-ONNX",
                sv.display_name,
                sv.speaker_name(sid)
            )
        } else {
            format!("{} · Sherpa-ONNX", sv.display_name)
        };
        let storage_val = if sv.id == catalog::FREE_VOICE_ID && sid == 0 {
            gestu_win::speech::JENNY_LABEL.to_string()
        } else {
            sv.storage_key(sid)
        };
        let is_act = active_voice_id == Some(sv.id);
        voice_entries.push((label, storage_val, is_act));
    }
    for v in &sapi_voices {
        let is_act = !is_sherpa && cur_voice.eq_ignore_ascii_case(v);
        voice_entries.push((v.clone(), v.clone(), is_act));
    }

    let is_dictating = ctrl.is_dictating.load(Ordering::Relaxed);
    let downloading_voice_id = read_recover(&ctrl.speech_pack.downloading_voice_id).clone();
    let voice_dl_pct = ctrl.speech_pack.voice_percent.load(Ordering::Acquire);

    let c_aloud = ctrl.clone();
    let c_test = ctrl.clone();
    let c_stop = ctrl.clone();
    let c_dict = ctrl.clone();

    let voice_dropdown_open = *read_recover(&inputs.open_dropdown) == Some("voice");
    let speaker_dropdown_open = *read_recover(&inputs.open_dropdown) == Some("voice-speaker");
    let voice_dropdown_slot = inputs.open_dropdown.clone();
    let voice_current_label = if let Some(sel) = active_sherpa {
        sel.full_label()
    } else if cur_voice.trim().is_empty() {
        "System Default".to_string()
    } else {
        cur_voice.clone()
    };
    let c_voice_spd = ctrl.clone();
    let c_voice_pitch = ctrl.clone();
    let line = hairline(palette);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::VOICE_CHAT),
            |card| {
                let c = ctrl.clone();
                let start = ctrl.clone();
                let wake = ctrl.clone();
                let preview = ctrl.clone();
                let title = if let Some(sel) = active_sherpa {
                    format!("{} · {}", sel.short_label(), sel.voice.language_tag)
                } else {
                    "Hands-free voice chat".to_string()
                };
                let status = if installing {
                    format!("Preparing Jenny and English recognition · {percent}%")
                } else if is_sherpa {
                    "Sherpa-ONNX · Microphone audio and neural voice synthesis stay on this PC."
                        .into()
                } else if ready {
                    "Jenny and English speech recognition are installed on this PC.".into()
                } else if private {
                    "Total Privacy is on. Downloading the Jenny pack requires a connection.".into()
                } else {
                    "Add Jenny and English speech recognition for on-device audio processing."
                        .into()
                };
                let controls = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(9.0))
                    .when(!ready && (!private || installing), |el| {
                        el.child(action_pill_icon(
                            "sherpa-setup",
                            Some(if installing {
                                IconName::X
                            } else {
                                IconName::AudioLines
                            }),
                            if installing {
                                "Cancel download"
                            } else {
                                "Install Speech Pack · 301 MB"
                            },
                            !installing,
                            false,
                            palette,
                            move |_, cx| {
                                if installing {
                                    c.speech_pack.cancel.store(true, Ordering::Release);
                                } else {
                                    c.install_speech_pack();
                                }
                                cx.refresh_windows();
                            },
                        ))
                    })
                    .when(ready && !is_sherpa, |el| {
                        let c_use = ctrl.clone();
                        el.child(action_pill_icon(
                            "sherpa-use-jenny",
                            Some(IconName::AudioLines),
                            "Use Jenny",
                            true,
                            false,
                            palette,
                            move |_, cx| {
                                c_use.select_sherpa_voice(catalog::FREE_VOICE_ID, 0);
                                cx.refresh_windows();
                            },
                        ))
                    })
                    .when_some(active_sherpa, |el, sel| {
                        let vid = sel.voice.id;
                        let sid = sel.speaker_index;
                        let label = format!("Preview {}", sel.short_label());
                        el.child(action_pill_icon(
                            "preview-sherpa-active",
                            Some(IconName::Play),
                            label,
                            false,
                            false,
                            palette,
                            move |_, _| preview.preview_sherpa_voice(vid, sid),
                        ))
                    })
                    .child(action_pill_icon(
                        "voice-live",
                        Some(IconName::Mic),
                        if live {
                            "End voice chat"
                        } else {
                            "Start voice chat · F9"
                        },
                        !live,
                        live,
                        palette,
                        move |_, cx| {
                            start.toggle_voice_mode();
                            cx.refresh_windows();
                        },
                    ))
                    .when(ready && !live, |el| {
                        el.child(action_pill_icon(
                            "voice-wake",
                            Some(IconName::AudioLines),
                            "Start with Hey Gestu",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                wake.start_with_wake_word();
                                cx.refresh_windows();
                            },
                        ))
                    });
                let always_wake = ctrl.settings.wake_word_always_on();
                let c_always_wake = ctrl.clone();
                card.child(card_header(
                    IconName::AudioLines,
                    &title,
                    Some(&status),
                    palette,
                ))
                .child(controls)
                .when(ready, |el| {
                    el.child(toggle_row(
                        "voice-always-on-wake-toggle",
                        Some(IconName::Mic),
                        "Always listen for hotwords while Gestu is running",
                        "Local offline standby · wake anytime with “Hey Gestu”, “Hey Agent”, “Hey G”, or “One more thing”",
                        always_wake,
                        palette,
                        move |_, cx| {
                            let next = !always_wake;
                            c_always_wake.settings.set_wake_word_always_on(next);
                            if next {
                                c_always_wake.start_background_wake_standby();
                            } else if c_always_wake.capture.waiting.load(Ordering::SeqCst) {
                                c_always_wake.end_voice_session();
                            }
                            cx.refresh_windows();
                        },
                    ))
                })
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Speech recognition and playback run locally. Transcripts and requests can go to your selected service. F9 toggles voice. End turns off listening."),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(if ready {
                            "Hey Gestu mode keeps the mic on locally, even during replies. Wake with “Hey Gestu”, “Hey G”, “Agent”, or “One more thing”. Interrupt with “Hold on” or “Stop talking”. Say “Go to sleep” to stand by or “Chill out” / “Stop listening” to turn the mic off."
                        } else {
                            "Install the speech pack to enable the optional “Hey Gestu” wake word and hands-free English recognition."
                        }),
                )
            },
        ))
        .child(settings_card_with(palette, false, |card| {
            use crate::voice::overlay::*;
            let mut card=card.child(card_header(IconName::AudioLines, "Desktop ticker & control glow",
                Some("Click for History and Files. Drag to move. Hover for recent messages. Click − to hide early or double-click to keep it folded. Scroll long text or hold Ctrl and scroll to adjust opacity."), palette));
            for (key,title,hint,default) in [
                (SHOW,"Always-on-top ticker","Follow the active task and switch to voice automatically when you talk. Shows the last two exchanges between tasks.",true),
                (PRIVATE,"Status only","Hide conversation text and live task summaries on the desktop.",false),
                (AWAKE,"Hands-free with display off","Prevent automatic sleep while voice chat or wake-word standby is on. The display can still turn off. Uses more battery.",true),
                (GLOW,"Screen edge glow","Green for screen reading. Red and gold for mouse or keyboard control.",true),
            ] {
                let enabled=ctrl.settings.raw().get_bool(key).unwrap_or(default);
                let c=ctrl.clone();
                card=card.child(toggle_row(key,None,title,hint,enabled,palette,move |_,cx|{
                    c.settings.raw().put_bool(key,!enabled);
                    cx.refresh_windows();
                }));
            }
            if ctrl.settings.raw().get_bool(SHOW).unwrap_or(true){
                for (key,label,default,min,max,step,unit) in [
                    (OPACITY,"Opacity",90,25.,100.,5.,"%"),
                    (WIDTH,"Width",320,230.,520.,10.," px"),
                    (SIZE,"Text size",12,10.,20.,1.," px"),
                ]{
                    let c=ctrl.clone();
                    card=card.child(field_label(label,palette)).child(settings_slider(key,
                        ctrl.settings.raw().get_int(key).unwrap_or(default) as f32,min,max,step,
                        move |v| format!("{v:.0}{unit}"),palette,slider_drag_state(&inputs.slider_drags,key),
                        Arc::new(move |v|c.settings.raw().put_int(key,v.round() as i32))));
                }
                let c=ctrl.clone();
                card=card.child(action_pill("reset-ticker","Reset ticker to upper left",false,false,palette,move|_,cx|{
                    for key in [POSITION,COMPACT,OPACITY,SIZE,WIDTH]{c.settings.remove(key);}
                    cx.refresh_windows();
                }));
            }
            card
        }))
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::VOICE_TTS),
            |card| {
                let mut card = card
                    .child(card_header(
                        IconName::Volume2,
                        "Spoken replies & Sherpa-ONNX adjustments",
                        Some("Choose any installed neural or Windows voice and fine-tune speed, expressiveness, rhythm, and pauses."),
                        palette,
                    ))
                    .child(super::components::targeted_toggle_row(
                        inputs.is_highlighted("voice-read-aloud"),
                        "voice-read-aloud",
                        None,
                        "Read Replies Aloud",
                        "Automatically speak assistant responses aloud once generated.",
                        read_aloud,
                        palette,
                        move |_, cx| {
                            c_aloud.settings.set_read_replies_aloud(!read_aloud);
                            cx.refresh_windows();
                        },
                    ))
                    .child({
                        let conv_agent = ctrl.settings.voice_conversational_agent();
                        let c_conv = ctrl.clone();
                        toggle_row(
                            "voice-conversational-agent",
                            Some(IconName::Sparkles),
                            "Conversational Voice Agent",
                            "Talk while Gestu works. A separate voice conversation answers questions and passes actions to the main agent. Voice replies may use extra model calls.",
                            conv_agent,
                            palette,
                            move |_, cx| {
                                c_conv.settings.set_voice_conversational_agent(!conv_agent);
                                if conv_agent {
                                    c_conv.pause_local_voice();
                                } else {
                                    c_conv.resume_local_voice();
                                }
                                cx.refresh_windows();
                            },
                        )
                    })
                    .child({
                        let enabled = ctrl.settings.voice_spoken_progress();
                        let controller = ctrl.clone();
                        toggle_row(
                            "voice-spoken-progress",
                            Some(IconName::Sparkles),
                            "Spoken progress",
                            "During voice conversations, share brief updates as work progresses. Turn off to hear only replies and results.",
                            enabled,
                            palette,
                            move |_, cx| {
                                controller.settings.set_voice_spoken_progress(!enabled);
                                cx.refresh_windows();
                            },
                        )
                    })
                    .child(voice_persona_editor(ctrl, palette, inputs))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(action_pill_icon(
                                "voice-test-speak",
                                Some(IconName::Play),
                                "Test Speak",
                                true,
                                false,
                                palette,
                                move |_, _| {
                                    c_test.test_tts_speak("Hello from Gestu on Windows. Here is how your current voice adjustments sound.");
                                },
                            ))
                            .child(action_pill_icon(
                                "voice-stop-speak",
                                Some(IconName::Square),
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
                    .child(field_label("Active Voice", palette))
                    .child(settings_dropdown(
                        "voice",
                        "Active Voice",
                        None,
                        voice_current_label,
                        voice_dropdown_open,
                        voice_entries
                            .iter()
                            .map(|(label, _, active)| DropdownOption {
                                label: label.clone(),
                                active: *active,
                            })
                            .collect(),
                        palette,
                        dropdown_toggle(voice_dropdown_slot.clone(), "voice"),
                        {
                            let c_v = ctrl.clone();
                            let slot = voice_dropdown_slot.clone();
                            let values: Vec<String> =
                                voice_entries.into_iter().map(|(_, val, _)| val).collect();
                            Arc::new(move |i, _, cx| {
                                c_v.end_voice_session();
                                if let Some(val) = values.get(i) {
                                    c_v.settings.set_tts_voice(val);
                                }
                                close_dropdown(&slot);
                                cx.refresh_windows();
                            })
                        },
                    ));

                // Multi-speaker picker (Kokoro 54 speakers, VCTK 109, L2-ARCTIC 24, ARCTIC 18, LibriTTS-R 904)
                if let Some(sel) = active_sherpa
                    && sel.voice.is_multi_speaker()
                {
                    let total = sel.voice.speaker_names.len();
                    let cur_sid = sel.speaker_index;
                    let speaker_name = sel.voice.speaker_name(cur_sid);
                    let lang_hint = sel.voice.language_for_speaker(cur_sid);
                    let current_speaker_label = if lang_hint.is_empty() {
                        format!("#{} · {} ({} of {})", cur_sid + 1, speaker_name, cur_sid + 1, total)
                    } else {
                        format!(
                            "#{} · {} ({}) — {} of {}",
                            cur_sid + 1,
                            speaker_name,
                            lang_hint,
                            cur_sid + 1,
                            total
                        )
                    };

                    // Keep dropdown snappy even for 904-speaker LibriTTS-R by windowing around active index.
                    let window_cap = 60usize;
                    let win_start = if total <= window_cap {
                        0
                    } else {
                        cur_sid.saturating_sub(window_cap / 2).min(total - window_cap)
                    };
                    let win_end = (win_start + window_cap).min(total);
                    let speaker_opts: Vec<DropdownOption> = (win_start..win_end)
                        .map(|idx| {
                            let name = sel.voice.speaker_name(idx);
                            let lg = sel.voice.language_for_speaker(idx);
                            let label = if lg.is_empty() {
                                format!("#{} · {name}", idx + 1)
                            } else {
                                format!("#{} · {name} ({lg})", idx + 1)
                            };
                            DropdownOption {
                                label,
                                active: idx == cur_sid,
                            }
                        })
                        .collect();

                    let c_prev = ctrl.clone();
                    let c_next = ctrl.clone();
                    let c_jump_back = ctrl.clone();
                    let c_jump_fwd = ctrl.clone();
                    let c_prev_spk = ctrl.clone();
                    let c_pick = ctrl.clone();
                    let spk_slot = voice_dropdown_slot.clone();
                    let vid = sel.voice.id;

                    card = card
                        .child(field_label("Speaker", palette))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(action_pill_icon(
                                    "voice-speaker-prev",
                                    Some(IconName::ChevronLeft),
                                    "Prev",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        let next = if cur_sid == 0 { total - 1 } else { cur_sid - 1 };
                                        c_prev.select_sherpa_voice(vid, next);
                                        cx.refresh_windows();
                                    },
                                ))
                                .child(action_pill_icon(
                                    "voice-speaker-next",
                                    Some(IconName::ChevronRight),
                                    "Next",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        let next = (cur_sid + 1) % total;
                                        c_next.select_sherpa_voice(vid, next);
                                        cx.refresh_windows();
                                    },
                                ))
                                .when(total > 60, |row| {
                                    row.child(action_pill_icon(
                                        "voice-speaker-m25",
                                        None,
                                        "-25",
                                        false,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            let next = cur_sid.saturating_sub(25);
                                            c_jump_back.select_sherpa_voice(vid, next);
                                            cx.refresh_windows();
                                        },
                                    ))
                                    .child(action_pill_icon(
                                        "voice-speaker-p25",
                                        None,
                                        "+25",
                                        false,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            let next = (cur_sid + 25).min(total - 1);
                                            c_jump_fwd.select_sherpa_voice(vid, next);
                                            cx.refresh_windows();
                                        },
                                    ))
                                })
                                .child(action_pill_icon(
                                    "voice-speaker-preview",
                                    Some(IconName::Play),
                                    "Preview speaker",
                                    false,
                                    false,
                                    palette,
                                    move |_, _| {
                                        c_prev_spk.preview_sherpa_voice(vid, cur_sid);
                                    },
                                )),
                        )
                        .child(settings_dropdown(
                            "voice-speaker",
                            "Voice speaker",
                            None,
                            current_speaker_label,
                            speaker_dropdown_open,
                            speaker_opts,
                            palette,
                            dropdown_toggle(spk_slot.clone(), "voice-speaker"),
                            Arc::new(move |rel_i, _, cx| {
                                c_pick.select_sherpa_voice(vid, win_start + rel_i);
                                close_dropdown(&spk_slot);
                                cx.refresh_windows();
                            }),
                        ));
                }

                // Speech speed slider (drives Sherpa speed / length_scale and Windows SAPI rate)
                card = card
                    .child(field_label("Speech Speed", palette))
                    .child(settings_slider(
                        "voice-speed",
                        cur_speed,
                        0.6,
                        1.8,
                        0.05,
                        format_multiplier,
                        palette,
                        slider_drag_state(&inputs.slider_drags, "voice-speed"),
                        Arc::new(move |v| c_voice_spd.settings.set_tts_speed(v)),
                    ));

                // Sherpa-ONNX model-specific voice adjustments (Expressiveness, Rhythm, Pause Pacing)
                if let Some(sel) = active_sherpa {
                    let vid = sel.voice.id;
                    let tuning = ctrl.sherpa_tuning(vid);

                    if sel.voice.supports_noise_tuning() {
                        let c_noise = ctrl.clone();
                        card = card
                            .child(field_label("Expressiveness (noise_scale)", palette))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("Controls vocal inflection and prosody variation. Lower is calmer and steadier; higher is livelier."),
                            )
                            .child(settings_slider(
                                "voice-noise",
                                tuning.noise_scale,
                                catalog::SherpaTuning::NOISE_MIN,
                                catalog::SherpaTuning::NOISE_MAX,
                                0.05,
                                format_decimal,
                                palette,
                                slider_drag_state(&inputs.slider_drags, "voice-noise"),
                                Arc::new(move |v| {
                                    let mut t = c_noise.sherpa_tuning(vid);
                                    t.noise_scale = v;
                                    c_noise.set_sherpa_tuning(vid, t);
                                }),
                            ));
                    } else {
                        card = card.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Kokoro's expressiveness comes from its 54 distinct speakers — switch speakers above and tune speed or pause pacing below."),
                        );
                    }

                    if sel.voice.supports_rhythm_tuning() {
                        let c_rhythm = ctrl.clone();
                        card = card
                            .child(field_label("Rhythm Variation (noise_scale_w)", palette))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("Controls phoneme-duration and cadence variability across sentences."),
                            )
                            .child(settings_slider(
                                "voice-rhythm",
                                tuning.noise_scale_w,
                                catalog::SherpaTuning::NOISE_MIN,
                                catalog::SherpaTuning::NOISE_MAX,
                                0.05,
                                format_decimal,
                                palette,
                                slider_drag_state(&inputs.slider_drags, "voice-rhythm"),
                                Arc::new(move |v| {
                                    let mut t = c_rhythm.sherpa_tuning(vid);
                                    t.noise_scale_w = v;
                                    c_rhythm.set_sherpa_tuning(vid, t);
                                }),
                            ));
                    }

                    let c_sil = ctrl.clone();
                    let c_reset_t = ctrl.clone();
                    let def_t = sel.voice.default_tuning;
                    let default_hint = if sel.voice.supports_rhythm_tuning() {
                        format!(
                            "Model defaults: expressiveness {:.2}, rhythm {:.2}, pauses {:.2}x",
                            def_t.noise_scale, def_t.noise_scale_w, def_t.silence_scale
                        )
                    } else if sel.voice.supports_noise_tuning() {
                        format!(
                            "Model defaults: expressiveness {:.2}, pauses {:.2}x",
                            def_t.noise_scale, def_t.silence_scale
                        )
                    } else {
                        format!("Model defaults: speed 1.00x, pauses {:.2}x", def_t.silence_scale)
                    };
                    card = card
                        .child(field_label("Pause Pacing (silence_scale)", palette))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Scales natural breath pauses between clauses and sentences."),
                        )
                        .child(settings_slider(
                            "voice-silence",
                            tuning.silence_scale,
                            catalog::SherpaTuning::SILENCE_MIN,
                            catalog::SherpaTuning::SILENCE_MAX,
                            0.05,
                            format_multiplier,
                            palette,
                            slider_drag_state(&inputs.slider_drags, "voice-silence"),
                            Arc::new(move |v| {
                                let mut t = c_sil.sherpa_tuning(vid);
                                t.silence_scale = v;
                                c_sil.set_sherpa_tuning(vid, t);
                            }),
                        ))
                        .child(
                            div()
                                .pt(px(2.0))
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(default_hint),
                                )
                                .child(action_pill_icon(
                                    "voice-tuning-reset",
                                    Some(IconName::RotateCcw),
                                    "Reset Voice Defaults",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
                                        c_reset_t.reset_sherpa_tuning(vid);
                                        cx.refresh_windows();
                                    },
                                )),
                        );
                } else {
                    card = card
                        .child(field_label("Speech Pitch", palette))
                        .child(settings_slider(
                            "voice-pitch",
                            cur_pitch,
                            0.75,
                            1.3,
                            0.05,
                            format_multiplier,
                            palette,
                            slider_drag_state(&inputs.slider_drags, "voice-pitch"),
                            Arc::new(move |v| c_voice_pitch.settings.set_tts_pitch(v)),
                        ));
                }

                card
            },
        ))
        // 3. Full On-Device Sherpa-ONNX Neural Voice Catalog (18 models, 1,100+ speakers)
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::VOICE_CATALOG),
            |card| {
                let installed_count = installed_sherpa.len();
                let subtitle = format!(
                    "{installed_count} of {} neural voice models installed on this PC. Shared eSpeak data is reused automatically so extra voices download fast.",
                    catalog::VOICES.len()
                );
                let mut rows = div().w_full().flex().flex_col().gap(px(8.0));
                for voice in catalog::VOICES {
                    let is_inst = store::is_installed(&ctrl.data_dir, voice);
                    let is_act = active_voice_id == Some(voice.id);
                    let is_dl = downloading_voice_id.as_deref() == Some(voice.id);
                    let other_dl = downloading_voice_id.is_some() && !is_dl;
                    let removable = store::is_removable(&ctrl.data_dir, voice);
                    let vid = voice.id;
                    let size_lbl = catalog::format_bytes_mb(voice.total_download_bytes());
                    let rate_khz = format!("{} kHz", voice.sample_rate / 1000);
                    let meta_line = if voice.is_multi_speaker() {
                        format!(
                            "{} · {} speakers · {} · {}",
                            voice.kind.badge(),
                            voice.speaker_names.len(),
                            rate_khz,
                            size_lbl
                        )
                    } else {
                        format!("{} · {} · {}", voice.kind.badge(), rate_khz, size_lbl)
                    };

                    let c_use = ctrl.clone();
                    let c_prev = ctrl.clone();
                    let c_dl = ctrl.clone();
                    let c_cancel = ctrl.clone();
                    let c_del = ctrl.clone();
                    let prev_sid = if is_act { active_speaker_idx } else { 0 };

                    let mut actions = div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0));

                    let voice_locked = ctrl.is_sherpa_voice_locked(vid);
                    if voice_locked {
                        actions = actions.child(action_pill_icon(
                            format!("voice-pro-{vid}"),
                            Some(IconName::Lock),
                            "Pro",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                c_use.notify_feature_locked(gestu_llm::pro::ProFeature::PremiumVoices);
                                cx.refresh_windows();
                            },
                        ));
                    } else if is_inst {
                        if is_act {
                            actions = actions.child(status_badge(
                                "Active",
                                Some(IconName::Check),
                                BadgeTone::Primary,
                                palette,
                            ));
                        } else {
                            actions = actions.child(action_pill_icon(
                                format!("voice-use-{vid}"),
                                Some(IconName::Check),
                                "Use",
                                true,
                                false,
                                palette,
                                move |_, cx| {
                                    c_use.select_sherpa_voice(vid, 0);
                                    cx.refresh_windows();
                                },
                            ));
                        }
                        actions = actions.child(action_pill_icon(
                            format!("voice-preview-{vid}"),
                            Some(IconName::Play),
                            "Preview",
                            false,
                            false,
                            palette,
                            move |_, _| {
                                c_prev.preview_sherpa_voice(vid, prev_sid);
                            },
                        ));
                        if removable {
                            actions = actions.child(action_pill_icon(
                                format!("voice-del-{vid}"),
                                Some(IconName::Trash),
                                "Remove",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    c_del.delete_sherpa_voice(vid);
                                    cx.refresh_windows();
                                },
                            ));
                        }
                    } else if is_dl {
                        actions = actions
                            .child(status_badge(
                                format!("Downloading · {voice_dl_pct}%"),
                                Some(IconName::Download),
                                BadgeTone::Secondary,
                                palette,
                            ))
                            .child(action_pill_icon(
                                format!("voice-cancel-{vid}"),
                                Some(IconName::X),
                                "Cancel",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    c_cancel.cancel_sherpa_voice_download();
                                    cx.refresh_windows();
                                },
                            ));
                    } else if !private && !other_dl {
                        actions = actions.child(action_pill_icon(
                            format!("voice-dl-{vid}"),
                            Some(IconName::Download),
                            format!("Download · {size_lbl}"),
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                c_dl.download_sherpa_voice(vid);
                                cx.refresh_windows();
                            },
                        ));
                    } else if private {
                        actions = actions.child(status_badge(
                            "Offline",
                            None,
                            BadgeTone::Neutral,
                            palette,
                        ));
                    } else {
                        actions = actions.child(status_badge(
                            "Queued",
                            None,
                            BadgeTone::Neutral,
                            palette,
                        ));
                    }

                    rows = rows.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(GestuRadius::CONTROL))
                            .bg(argb_to_hsla(if is_act {
                                palette.surface_container_high
                            } else {
                                palette.surface_container_low
                            }))
                            .border_1()
                            .border_color(if is_act {
                                argb_alpha(palette.primary, 0.45)
                            } else {
                                line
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
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(argb_to_hsla(palette.on_background))
                                                    .child(voice.display_name),
                                            )
                                            .child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.5))
                                                    .rounded(px(GestuRadius::SNUG))
                                                    .bg(argb_to_hsla(palette.surface_container))
                                                    .font_family("JetBrains Mono")
                                                    .text_size(px(10.5))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(meta_line),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(voice.description),
                                    ),
                            )
                            .child(actions),
                    );
                }

                card.child(card_header(
                    IconName::SlidersHorizontal,
                    "Sherpa-ONNX Neural Voice Catalog",
                    Some(&subtitle),
                    palette,
                ))
                .child(rows)
            },
        ))
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::VOICE_MIC_TRIGGER),
            |card| {
                use gestu_win::speech::asr_catalog;

                let active_asr = ctrl.active_asr_model();
                let asr_dl_id = read_recover(&ctrl.speech_pack.downloading_asr_id).clone();
                let asr_dl_pct = ctrl.speech_pack.asr_percent.load(Ordering::Acquire);
                let saved_mic = ctrl.settings.stt_input_device();
                let default_mic = read_recover(&ctrl.speech_pack.default_input_device).clone();
                let input_devices = read_recover(&ctrl.speech_pack.input_devices).clone();
                let pause_timeout = ctrl.settings.stt_pause_timeout();
                let live_partial = read_recover(&ctrl.dictation_partial).clone();

                let default_mic_label = match default_mic.as_deref() {
                    Some(name) if !name.trim().is_empty() => {
                        format!("System Default ({name})")
                    }
                    _ => "System Default Microphone".to_string(),
                };
                let mut mic_entries: Vec<(String, String, bool)> = vec![(
                    default_mic_label.clone(),
                    String::new(),
                    saved_mic.trim().is_empty(),
                )];
                for dev in &input_devices {
                    let is_act = !saved_mic.trim().is_empty()
                        && dev.eq_ignore_ascii_case(saved_mic.trim());
                    mic_entries.push((dev.clone(), dev.clone(), is_act));
                }
                if !saved_mic.trim().is_empty()
                    && !mic_entries.iter().any(|(_, v, _)| v.eq_ignore_ascii_case(saved_mic.trim()))
                {
                    mic_entries.push((
                        format!("{saved_mic} (not currently detected)"),
                        saved_mic.clone(),
                        true,
                    ));
                }
                let mic_current_label = mic_entries
                    .iter()
                    .find(|(_, _, a)| *a)
                    .map(|(l, _, _)| l.clone())
                    .unwrap_or(default_mic_label);
                let mic_dropdown_open =
                    *read_recover(&inputs.open_dropdown) == Some("voice-input-mic");
                let mic_dropdown_slot = inputs.open_dropdown.clone();
                let mic_values: Vec<String> =
                    mic_entries.iter().map(|(_, v, _)| v.clone()).collect();
                let c_refresh_mics = ctrl.clone();

                let subtitle = if ready {
                    format!(
                        "Active recognizer: {} · beam search + noise/gain conditioning",
                        active_asr.display_name
                    )
                } else {
                    "Install the Speech Pack above for local Sherpa-ONNX recognition (currently using Windows SAPI)".to_string()
                };

                let mut pause_row = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0));
                for (lbl, secs) in [
                    ("Fast · 1.0s", 1.0f32),
                    ("Balanced · 1.6s", 1.6f32),
                    ("Patient · 2.2s", 2.2f32),
                    ("Long · 3.0s", 3.0f32),
                ] {
                    let active_preset = (pause_timeout - secs).abs() < 0.15;
                    let c_p = ctrl.clone();
                    pause_row = pause_row.child(action_pill_icon(
                        format!("stt-pause-{}", (secs * 10.0).round() as i32),
                        None,
                        lbl,
                        active_preset,
                        false,
                        palette,
                        move |_, cx| {
                            c_p.settings.set_stt_pause_timeout(secs);
                            if c_p.voice_mode() || c_p.is_dictating.load(Ordering::SeqCst) {
                                c_p.end_voice_session();
                            }
                            cx.refresh_windows();
                        },
                    ));
                }

                let mut asr_rows = div().w_full().flex().flex_col().gap(px(8.0));
                let line = argb_alpha(palette.outline_variant, 0.72);
                for model in asr_catalog::ASR_MODELS {
                    let installed = asr_catalog::is_installed(&ctrl.data_dir, model);
                    let removable = asr_catalog::is_removable(&ctrl.data_dir, model);
                    let is_act = ready && active_asr.id == model.id;
                    let is_dl = asr_dl_id.as_deref() == Some(model.id);
                    let other_dl = asr_dl_id.is_some() && !is_dl;
                    let mid = model.id;
                    let size_lbl = if model.builtin_in_pack {
                        format!("~{} MB · pack", model.approx_size_mb)
                    } else {
                        format!("~{} MB", model.approx_size_mb)
                    };

                    let mut actions = div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0));
                    if installed {
                        if is_act {
                            actions = actions.child(status_badge(
                                "Active",
                                Some(IconName::Check),
                                BadgeTone::Primary,
                                palette,
                            ));
                        } else if ready {
                            let c_use = ctrl.clone();
                            actions = actions.child(action_pill_icon(
                                format!("asr-use-{mid}"),
                                Some(IconName::Check),
                                "Use",
                                true,
                                false,
                                palette,
                                move |_, cx| {
                                    c_use.select_asr_model(mid);
                                    cx.refresh_windows();
                                },
                            ));
                        }
                        if removable {
                            let c_del = ctrl.clone();
                            actions = actions.child(action_pill_icon(
                                format!("asr-del-{mid}"),
                                Some(IconName::Trash),
                                "Remove",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    c_del.delete_asr_model(mid);
                                    cx.refresh_windows();
                                },
                            ));
                        }
                    } else if model.builtin_in_pack {
                        actions = actions.child(status_badge(
                            "In Speech Pack",
                            None,
                            BadgeTone::Neutral,
                            palette,
                        ));
                    } else if is_dl {
                        let c_cancel = ctrl.clone();
                        actions = actions
                            .child(status_badge(
                                &format!("Downloading · {asr_dl_pct}%"),
                                Some(IconName::Download),
                                BadgeTone::Secondary,
                                palette,
                            ))
                            .child(action_pill_icon(
                                format!("asr-cancel-{mid}"),
                                Some(IconName::X),
                                "Cancel",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    c_cancel.cancel_asr_download();
                                    cx.refresh_windows();
                                },
                            ));
                    } else if !private && !other_dl {
                        let c_dl = ctrl.clone();
                        actions = actions.child(action_pill_icon(
                            format!("asr-dl-{mid}"),
                            Some(IconName::Download),
                            format!("Download · ~{} MB", model.approx_size_mb),
                            model.id == "parakeet-tdt-0.6b-v2",
                            false,
                            palette,
                            move |_, cx| {
                                c_dl.download_asr_model(mid);
                                cx.refresh_windows();
                            },
                        ));
                    } else if private {
                        actions = actions.child(status_badge(
                            "Offline",
                            None,
                            BadgeTone::Neutral,
                            palette,
                        ));
                    } else {
                        actions = actions.child(status_badge(
                            "Queued",
                            None,
                            BadgeTone::Neutral,
                            palette,
                        ));
                    }

                    asr_rows = asr_rows.child(
                        div()
                            .w_full()
                            .px(px(12.0))
                            .py(px(10.0))
                            .rounded(px(GestuRadius::CONTROL))
                            .bg(argb_to_hsla(if is_act {
                                palette.surface_container_high
                            } else {
                                palette.surface_container_low
                            }))
                            .border_1()
                            .border_color(if is_act {
                                argb_alpha(palette.primary, 0.45)
                            } else {
                                line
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
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(argb_to_hsla(palette.on_background))
                                                    .child(model.display_name),
                                            )
                                            .child(
                                                div()
                                                    .px(px(6.0))
                                                    .py(px(1.5))
                                                    .rounded(px(GestuRadius::SNUG))
                                                    .bg(argb_to_hsla(palette.surface_container))
                                                    .font_family("JetBrains Mono")
                                                    .text_size(px(10.5))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(format!("{} · {size_lbl}", model.badge)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(model.summary),
                                    ),
                            )
                            .child(actions),
                    );
                }

                card.child(card_header(
                    IconName::Mic,
                    "Voice Input & Speech Recognition",
                    Some(&subtitle),
                    palette,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_end()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(168.0))
                                .flex()
                                .flex_col()
                                .gap(px(6.0))
                                .child(field_label("Input Microphone", palette))
                                .child(settings_dropdown(
                                    "voice-input-mic",
                                    "Input Microphone",
                                    inputs.is_highlighted(card_ids::VOICE_MIC_TRIGGER).control_focus(),
                                    mic_current_label,
                                    mic_dropdown_open,
                                    mic_entries
                                        .iter()
                                        .map(|(label, _, active)| DropdownOption {
                                            label: label.clone(),
                                            active: *active,
                                        })
                                        .collect(),
                                    palette,
                                    dropdown_toggle(mic_dropdown_slot.clone(), "voice-input-mic"),
                                    {
                                        let c_m = ctrl.clone();
                                        let slot = mic_dropdown_slot.clone();
                                        Arc::new(move |idx, _, cx| {
                                            if let Some(val) = mic_values.get(idx) {
                                                c_m.settings.set_stt_input_device(val);
                                                if c_m.voice_mode()
                                                    || c_m.is_dictating.load(Ordering::SeqCst)
                                                {
                                                    c_m.end_voice_session();
                                                }
                                            }
                                            close_dropdown(&slot);
                                            cx.refresh_windows();
                                        })
                                    },
                                )),
                        )
                        .child(action_pill_icon(
                            "voice-refresh-mics",
                            Some(IconName::RotateCcw),
                            "Refresh Mics",
                            false,
                            false,
                            palette,
                            move |_, cx| {
                                c_refresh_mics.refresh_input_devices();
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(field_label(
                            "Silence Pause Before Sending (prevents mid-sentence cutoffs)",
                            palette,
                        ))
                        .child(pause_row),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(10.0))
                        .child(action_pill_icon(
                            "voice-toggle-dictation",
                            Some(if is_dictating { IconName::MicOff } else { IconName::Mic }),
                            if is_dictating { "Stop Dictation" } else { "Test Dictation" },
                            !is_dictating,
                            is_dictating,
                            palette,
                            move |_, cx| {
                                if c_dict.voice_mode() { c_dict.end_voice_session(); }
                                else { c_dict.toggle_dictation(); }
                                cx.refresh_windows();
                            },
                        ))
                        .child(status_badge(
                            if !is_dictating { "Idle" }
                            else if ctrl.capture.waiting.load(Ordering::SeqCst) { "Wake word" }
                            else if ctrl.capture.processing.load(Ordering::SeqCst) { "Transcribing" }
                            else if ctrl.capture.ready.load(Ordering::SeqCst) { "Listening" }
                            else { "Starting mic" },
                            Some(IconName::AudioLines),
                            if is_dictating {
                                BadgeTone::Secondary
                            } else {
                                BadgeTone::Neutral
                            },
                            palette,
                        ))
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .whitespace_normal()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(if !live_partial.trim().is_empty() {
                                    format!("Heard: “{live_partial}”")
                                } else if is_dictating {
                                    "Listening — speak naturally and pause when done.".to_string()
                                } else {
                                    "Dictation adds text to your draft. You choose when to send."
                                        .to_string()
                                }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .pt(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(field_label("On-Device Speech Recognition Models (ASR)", palette))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Upgrade from Whisper Base to NVIDIA Parakeet TDT 0.6B v2 for dramatically sharper accuracy, automatic punctuation, and long-utterance support on CPU."),
                        )
                        .child(asr_rows),
                )
            },
        ))
}

pub(super) fn voice_persona_editor(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    div().w_full().min_w_0().flex().flex_col().gap(px(8.0))
        .child(field_label("Voice persona prompt", palette))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child("Describe how the voice agent should speak, handle corrections and ask questions. Changes apply to the next voice reply and spoken summaries. Chat instructions stay separate."),
        )
        .child(themed_textarea_box(
            palette,
            Textarea::new(&inputs.voice_agent_persona),
        ))
        .child({
            let persona_in = inputs.voice_agent_persona.clone();
            let persona_reset_in = inputs.voice_agent_persona.clone();
            let c_save_p = ctrl.clone();
            let c_reset_p = ctrl.clone();
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(action_pill_icon(
                    "voice-persona-save",
                    Some(IconName::Save),
                    "Save persona",
                    true,
                    false,
                    palette,
                    move |window, cx| {
                        let val = persona_in.read(cx).value().to_string();
                        c_save_p.settings.set_voice_agent_persona(&val);
                        let saved = c_save_p.settings.voice_agent_persona();
                        persona_in.update(cx, |s, c| s.set_value(saved, window, c));
                        let _ = c_save_p.ui_tx.send(UiNotification::StatusMessage(
                            "Voice agent persona saved.".into(),
                        ));
                        cx.refresh_windows();
                    },
                ))
                .child(action_pill_icon(
                    "voice-persona-reset",
                    Some(IconName::RotateCcw),
                    "Restore default",
                    false,
                    false,
                    palette,
                    move |window, cx| {
                        let def = gestu_storage::settings::DEFAULT_VOICE_AGENT_PERSONA;
                        c_reset_p.settings.set_voice_agent_persona(def);
                        persona_reset_in.update(cx, |s, c| s.set_value(def, window, c));
                        let _ = c_reset_p.ui_tx.send(UiNotification::StatusMessage(
                            "Voice agent persona reset to friendly default.".into(),
                        ));
                        cx.refresh_windows();
                    },
                ))
        })
}
