//! Settings Sections: General, Theme & Canvas, Agent/Soul/Memory, and Voice & Audio.

use std::sync::{Arc, RwLock};
use crate::turn_runtime::{read_recover, write_recover};
use std::sync::atomic::Ordering;

use gestu_storage::import_export::{ImportSection, export_to_json, import_from_json};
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

use super::backup_crypto::{decrypt_backup_bytes, encrypt_backup_gss1};
use super::components::{
    BadgeTone, DropdownOption, action_pill, action_pill_icon, card_header, chip_pill,
    field_label, settings_card_with, settings_dropdown, settings_slider, slider_drag_state,
    status_badge, themed_input_box, themed_textarea_box, toggle_row,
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
    let full_access = ctrl.settings.is_full_access_mode();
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
                .child(toggle_row(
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
                .child(toggle_row(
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
                .child(toggle_row(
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
                .child(toggle_row(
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
                .child(toggle_row(
                    "gen-full-access-toggle",
                    None,
                    "Autonomous Execution Without Confirmation",
                    if full_access {
                        "CAUTION: Full Access Mode is ACTIVE. Destructive file, shell, and desktop tools execute without asking."
                    } else {
                        "Recommended OFF for day-to-day work. Turn on only when you explicitly want autonomous execution."
                    },
                    full_access,
                    palette,
                    move |_, cx| {
                        c_full.settings.set_full_access_mode(!full_access);
                        cx.refresh_windows();
                    },
                ))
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
                .child(toggle_row(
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
                                                .child("Passphrase-Encrypted Backup (.gss1)"),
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
                                    Some(IconName::Download),
                                    "Export Encrypted (.gss1)",
                                    true,
                                    false,
                                    palette,
                                    move |_, cx| {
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
                                                    "Enter a passphrase before exporting an encrypted .gss1 backup.".into(),
                                                ),
                                            );
                                            return;
                                        }
                                        let c_bg = c_exp_gss1.clone();
                                        crate::dialogs::run(
                                            cx,
                                            || {
                                                rfd::FileDialog::new()
                                                    .add_filter("Gestu Encrypted Backup", &["gss1"])
                                                    .set_file_name("gestu-backup.gss1")
                                                    .save_file()
                                            },
                                            move |path, _| {
                                                let _ = c_bg.ui_tx.send(
                                                    UiNotification::StatusMessage(
                                                        "Encrypting and writing .gss1 backup...".into(),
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
                                                        encrypt_backup_gss1(&bytes, &pass)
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
                                    "Import Encrypted (.gss1)",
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
                                                    "Enter the backup passphrase before importing .gss1.".into(),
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
                                                            import_from_json(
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
                                                                "Decrypted & imported {applied} section(s) from {}",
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
                                        .child("Plaintext JSON is unencrypted and contains raw API keys if Services is selected. Prefer encrypted .gss1 backups."),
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
                                    "Export Plaintext JSON...",
                                    false,
                                    false,
                                    palette,
                                    move |_, cx| {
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
                                    "Import Plaintext JSON...",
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
                                                            import_from_json(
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
                                                                "Imported {applied} section(s) from {}",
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

    let p_swatch = parse_hex_argb(&ctrl.settings.custom_theme_primary_hex())
        .unwrap_or(palette.primary);
    let s_swatch = parse_hex_argb(&ctrl.settings.custom_theme_secondary_hex())
        .unwrap_or(palette.secondary);
    let b_swatch = parse_hex_argb(&ctrl.settings.custom_theme_background_hex())
        .unwrap_or(palette.background);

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
    let editing_memory = read_recover(&inputs.editing_memory).clone();
    let memory_edit_in = inputs.memory_edit_input.clone();
    let editing_slot = inputs.editing_memory.clone();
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
                            Some(IconName::Save),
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
        .child(super::project_card::render(ctrl, palette, inputs, &memories))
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
                .child(toggle_row(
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
                .children(memories.into_iter().take(25).map(|m| {
                    let key = m.key.clone();
                    let label = format!(
                        "[{:?}] {}: {} (x{})",
                        m.category, m.key, m.content, m.hit_count
                    );
                    let content = m.content.clone();
                    let c_del = ctrl.clone();
                    if editing_memory.as_deref() == Some(key.as_str()) {
                        let c_save = ctrl.clone();
                        let save_key = key.clone();
                        let save_in = memory_edit_in.clone();
                        let save_slot = editing_slot.clone();
                        let c_cancel = editing_slot.clone();
                        return div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .p(px(10.0))
                            .rounded(px(GestuRadius::CONTROL))
                            .border_1()
                            .border_color(line)
                            .bg(argb_to_hsla(palette.surface_container))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(label),
                            )
                            .child(themed_textarea_box(
                                palette,
                                Textarea::new(&memory_edit_in),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(6.0))
                                    .child(action_pill(
                                        format!("mem-save-{}", save_key),
                                        "Save",
                                        true,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            let val =
                                                save_in.read(cx).value().trim().to_string();
                                            if !val.is_empty() {
                                                c_save.memory_store.update_content(
                                                    &save_key, &val,
                                                );
                                            }
                                            *write_recover(&save_slot) = None;
                                            cx.refresh_windows();
                                        },
                                    ))
                                    .child(action_pill(
                                        format!("mem-cancel-{}", key),
                                        "Cancel",
                                        false,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            *write_recover(&c_cancel) = None;
                                            cx.refresh_windows();
                                        },
                                    )),
                            );
                    }
                    let edit_key = key.clone();
                    let edit_content = content.clone();
                    let edit_in = memory_edit_in.clone();
                    let edit_slot = editing_slot.clone();
                    let del_key = key.clone();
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
                                .child(label),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(action_pill_icon(
                                    format!("mem-edit-{}", edit_key),
                                    Some(IconName::Pencil),
                                    "Edit",
                                    false,
                                    false,
                                    palette,
                                    move |window, cx| {
                                        edit_in.update(cx, |s, c| {
                                            s.set_value(edit_content.clone(), window, c)
                                        });
                                        *write_recover(&edit_slot) = Some(edit_key.clone());
                                        cx.refresh_windows();
                                    },
                                ))
                                .child(action_pill_icon(
                                    format!("mem-del-{}", del_key),
                                    Some(IconName::Trash),
                                    "Delete",
                                    false,
                                    true,
                                    palette,
                                    move |_, cx| {
                                        c_del.memory_store.forget(&del_key);
                                        cx.refresh_windows();
                                    },
                                )),
                        )
                }))
                .children(daily_entries.into_iter().rev().take(25).map(|e| {
                    let daily_key = format!("daily:{}", e.id);
                    let mut label = format!("{}: {}", e.date, e.content);
                    if !e.tags.is_empty() {
                        label.push_str(&format!(" [{}]", e.tags.join(", ")));
                    }
                    let content = e.content.clone();
                    let daily_id = e.id.clone();
                    if editing_memory.as_deref() == Some(daily_key.as_str()) {
                        let c_save = ctrl.clone();
                        let save_id = daily_id.clone();
                        let save_in = memory_edit_in.clone();
                        let save_slot = editing_slot.clone();
                        let c_cancel = editing_slot.clone();
                        return div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .p(px(10.0))
                            .rounded(px(GestuRadius::CONTROL))
                            .border_1()
                            .border_color(line)
                            .bg(argb_to_hsla(palette.surface_container))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(label),
                            )
                            .child(themed_textarea_box(
                                palette,
                                Textarea::new(&memory_edit_in),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(6.0))
                                    .child(action_pill(
                                        format!("daily-save-{}", save_id),
                                        "Save",
                                        true,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            let val =
                                                save_in.read(cx).value().trim().to_string();
                                            if !val.is_empty() {
                                                DailyMemoryLogStore::new(
                                                    c_save.settings.clone(),
                                                )
                                                .update_daily_entry(&save_id, &val);
                                            }
                                            *write_recover(&save_slot) = None;
                                            cx.refresh_windows();
                                        },
                                    ))
                                    .child(action_pill(
                                        format!("daily-cancel-{}", daily_id),
                                        "Cancel",
                                        false,
                                        false,
                                        palette,
                                        move |_, cx| {
                                            *write_recover(&c_cancel) = None;
                                            cx.refresh_windows();
                                        },
                                    )),
                            );
                    }
                    let edit_key = daily_key.clone();
                    let edit_content = content.clone();
                    let edit_in = memory_edit_in.clone();
                    let edit_slot = editing_slot.clone();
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
                                .child(label),
                        )
                        .child(action_pill_icon(
                            format!("daily-edit-{}", daily_id),
                            Some(IconName::Pencil),
                            "Edit",
                            false,
                            false,
                            palette,
                            move |window, cx| {
                                edit_in.update(cx, |s, c| {
                                    s.set_value(edit_content.clone(), window, c)
                                });
                                *write_recover(&edit_slot) = Some(edit_key.clone());
                                cx.refresh_windows();
                            },
                        ))
                }))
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
                .child(toggle_row(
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
                .child(field_label("Heartbeat Interval (minutes):", palette))
                .child(settings_slider(
                    "hb-interval",
                    hb.interval_minutes as f32,
                    15.0,
                    720.0,
                    15.0,
                    |v| format!("{} min", v.round() as i32),
                    palette,
                    slider_drag_state(&inputs.slider_drags, "hb-interval"),
                    Arc::new(move |v| {
                        let mut next = c_hb_int.heartbeat_store.config();
                        next.interval_minutes = v.round() as i32;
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
                        Some(IconName::Save),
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
    let meta = section_meta(SettingsSection::Voice);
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

    // Slider ranges span the former preset chips exactly (speed 0.6–1.8,
    // pitch 0.75–1.3); step 0.05 keeps every former preset value reachable.
    // (The storage setters clamp wider — 0.5–2.0 — unchanged.)
    let voice_dropdown_open = *read_recover(&inputs.open_dropdown) == Some("voice");
    let voice_dropdown_slot = inputs.open_dropdown.clone();
    let voice_current_label = if cur_voice.trim().is_empty() {
        "System Default".to_string()
    } else {
        cur_voice.clone()
    };
    let c_voice_spd = ctrl.clone();
    let c_voice_pitch = ctrl.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::VOICE_TTS),
            |card| {
                card.child(card_header(
                    IconName::Volume2,
                    "Windows Text-to-Speech (TTS)",
                    Some("Offline Windows speech synthesis"),
                    palette,
                ))
                .child(toggle_row(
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
                                c_test.test_tts_speak("Hello from Gestu on Windows.");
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
                .child(field_label("Installed Windows Voices:", palette))
                .child(settings_dropdown(
                    "voice",
                    voice_current_label,
                    voice_dropdown_open,
                    {
                        let mut opts = vec![DropdownOption {
                            label: "System Default".to_string(),
                            active: cur_voice.trim().is_empty(),
                        }];
                        opts.extend(voices.iter().map(|v| DropdownOption {
                            label: v.clone(),
                            active: cur_voice.eq_ignore_ascii_case(v),
                        }));
                        opts
                    },
                    palette,
                    dropdown_toggle(voice_dropdown_slot.clone(), "voice"),
                    {
                        let c_v = ctrl.clone();
                        let slot = voice_dropdown_slot.clone();
                        let voice_options: Vec<String> = voices.clone();
                        Arc::new(move |i, _, cx| {
                            match voice_options.get(i.wrapping_sub(1)) {
                                // Index 0 = "System Default", 1.. = installed voices.
                                _ if i == 0 => c_v.settings.set_tts_voice(""),
                                Some(v) => c_v.settings.set_tts_voice(v),
                                None => {}
                            }
                            close_dropdown(&slot);
                            cx.refresh_windows();
                        })
                    },
                ))
                .child(field_label("Speech Speed:", palette))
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
                ))
                .child(field_label("Speech Pitch:", palette))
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
                ))
            },
        ))
        .child(settings_card_with(
            palette,
            inputs.is_highlighted(card_ids::VOICE_STT),
            |card| {
                card.child(card_header(
                    IconName::Mic,
                    "Windows Dictation (STT)",
                    Some("Mic & dictation test"),
                    palette,
                ))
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
                                c_dict.toggle_dictation();
                                cx.refresh_windows();
                            },
                        ))
                        .child(status_badge(
                            if is_dictating { "Listening" } else { "Idle" },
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
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child(if is_dictating {
                                    "Listening via Windows microphone..."
                                } else {
                                    "Make sure Windows Speech Recognition & microphone permission are enabled."
                                }),
                        ),
                )
            },
        ))
}
