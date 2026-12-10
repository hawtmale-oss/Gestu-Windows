//! Settings Section 3: Services & Local AI (Cloud Providers, GGUF + Basalt/Adamant + SafeTensors
//! Local Models & Engines, Free Managed Cloud & Pro Licence).

use std::path::PathBuf;
use crate::turn_runtime::{read_recover, write_recover};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use gestu_llm::catalog::service_by_id;
use gestu_llm::local_engines::{
    SafeTensorsRuntime, discover_safetensors_runtime, find_basalt_executable,
};
use gestu_llm::local_llama::{LocalEngineState, find_llama_server_executable};
use gestu_llm::local_models::{LocalModelFormat, find_sibling_basalt_pack};
use gestu_storage::models::LocalEngineLaunchConfig;
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    Div, FontWeight, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{
    GestuRadius, page_header, pill_switch, pro_glow_card_plate,
};

use super::SettingsInputs;
use super::components::{
    BadgeTone, action_pill, action_pill_icon, card_header, chip_pill, field_label, format_bytes,
    settings_card_with, status_badge, themed_input_box, toggle_row,
};
use super::rail::section_meta;
use super::search::card_ids;

/// Cached runtime binary detection snapshot so we never shell/probe disk every render frame.
#[derive(Debug, Clone)]
pub struct LocalEngineProbeSnapshot {
    pub probed_at: Instant,
    pub llama_exe: Option<PathBuf>,
    pub basalt_exe: Option<PathBuf>,
    pub safetensors_runtime: Option<SafeTensorsRuntime>,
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

        Self {
            probed_at: Instant::now(),
            llama_exe,
            basalt_exe,
            safetensors_runtime,
        }
    }
}

fn get_or_refresh_probe(
    ctrl: &AppController,
    inputs: &SettingsInputs,
) -> LocalEngineProbeSnapshot {
    {
        let guard = read_recover(&inputs.local_engine_probe);
        if let Some(snap) = guard.as_ref()
            && snap.probed_at.elapsed() < Duration::from_secs(20)
        {
            return snap.clone();
        }
    }
    let fresh = LocalEngineProbeSnapshot::probe(ctrl);
    *write_recover(&inputs.local_engine_probe) = Some(fresh.clone());
    fresh
}

pub fn render_services(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::Services);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        .child(render_free_and_pro_card(ctrl, palette, inputs))
        .child(render_providers_card(ctrl, palette, inputs))
        .child(render_local_models_card(ctrl, palette, inputs))
        .child(render_local_engines_card(ctrl, palette, inputs))
}

fn render_providers_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let instances = ctrl.settings.configured_service_instances();
    let cur_id = ctrl.settings.current_service_id();
    let all_defs = ctrl.all_provider_defs();
    let total_instances = instances.len();
    let line = hairline(palette);
    // Expand state follows the existing selected-instance state: the current
    // instance's card is expanded (its option fields live inside its card),
    // every other card is collapsed to its header row.
    // Expand state: explicit per-instance set once the user toggles a
    // chevron; before that the active instance is expanded (its fields
    // live in the shared editor entities, so at most one card shows
    // fields — expanding another selects + loads it, collapsing the
    // active card is allowed and keeps unsaved edits in the entities).
    let add_open = *read_recover(&inputs.provider_add_open);
    let expanded_opt = read_recover(&inputs.provider_expanded).clone();

    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::SERVICES_PROVIDERS),
        |card| {
            card.child(card_header(
                IconName::Cloud,
                "Configured Providers & Fallback Order",
                Some("Provider order & fallback"),
                palette,
            ))
            .when(instances.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("No providers configured yet. Add a cloud provider or Local AI below."),
                )
            })
            .children(instances.into_iter().enumerate().map(|(idx, inst)| {
                let iid = inst.instance_id.clone();
                let sid = inst.service_id.clone();
                let is_active = iid == cur_id;
                let expanded = match &expanded_opt {
                    Some(set) => set.contains(&iid),
                    None => is_active,
                };
                let enabled = ctrl.settings.service_instance_enabled(&iid);
                let model_eff = ctrl.settings.instance_effective_model_id(&iid);
                let label = format!(
                    "{}. {} ({})",
                    idx + 1,
                    service_by_id(&sid).display_name,
                    if model_eff.is_empty() {
                        iid.as_str()
                    } else {
                        model_eff.as_str()
                    }
                );
                let cached_models = read_recover(&ctrl.fetched_models_cache)
                    .get(&iid)
                    .cloned()
                    .unwrap_or_default();

                let c_sel = ctrl.clone();
                let iid_sel = iid.clone();
                let exp_slot_sel = inputs.provider_expanded.clone();
                let k_load = inputs.provider_api_key.clone();
                let m_load = inputs.provider_model.clone();
                let b_load = inputs.provider_base_url.clone();

                let c_exp = ctrl.clone();
                let iid_exp = iid.clone();
                let cur_exp = cur_id.clone();
                let exp_slot = inputs.provider_expanded.clone();
                let k_exp = inputs.provider_api_key.clone();
                let m_exp = inputs.provider_model.clone();
                let b_exp = inputs.provider_base_url.clone();

                let c_en = ctrl.clone();
                let iid_en = iid.clone();
                let c_up = ctrl.clone();
                let iid_up = iid.clone();
                let c_dn = ctrl.clone();
                let iid_dn = iid.clone();

                let c_save = ctrl.clone();
                let iid_save = iid.clone();
                let k_ent = inputs.provider_api_key.clone();
                let m_ent = inputs.provider_model.clone();
                let b_ent = inputs.provider_base_url.clone();
                let c_fetch = ctrl.clone();
                let iid_fetch = iid.clone();
                let sid_fetch = sid.clone();
                let c_del = ctrl.clone();
                let iid_del = iid.clone();

                div()
                    .w_full()
                    .min_w_0()
                    .p(px(10.0))
                    .rounded(px(GestuRadius::CHIP))
                    .border_1()
                    .border_color(if is_active {
                        argb_alpha(palette.secondary, 0.55)
                    } else {
                        line
                    })
                    .bg(if is_active {
                        argb_to_hsla(palette.secondary_container)
                    } else {
                        argb_to_hsla(palette.surface_container)
                    })
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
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
                                    .text_size(px(13.0))
                                    .font_weight(if is_active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(if is_active {
                                        argb_to_hsla(palette.on_secondary_container)
                                    } else {
                                        argb_to_hsla(palette.on_background)
                                    })
                                    .on_click(move |_, window, cx| {
                                        c_sel.settings.set_current_service_id(&iid_sel);
                                        let key = c_sel.settings.instance_api_key(&iid_sel);
                                        let model = c_sel.settings.instance_model_id(&iid_sel);
                                        let base = c_sel.settings.instance_base_url(&iid_sel);
                                        k_load.update(cx, |s, c| s.set_value(key, window, c));
                                        m_load.update(cx, |s, c| s.set_value(model, window, c));
                                        b_load.update(cx, |s, c| s.set_value(base, window, c));
                                        *write_recover(&exp_slot_sel) =
                                            Some(std::collections::HashSet::from([iid_sel.clone()]));
                                        cx.refresh_windows();
                                    })
                                    .child(label),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .flex_shrink_0()
                                    .child(pill_switch(
                                        format!("inst-en-{iid}"),
                                        enabled,
                                        palette,
                                        move |_, cx| {
                                            c_en.settings.set_service_instance_enabled(&iid_en, !enabled);
                                            cx.refresh_windows();
                                        },
                                    ))
                                    .when(idx > 0, |e| {
                                        e.child(action_pill_icon(
                                            format!("inst-up-{iid}"),
                                            Some(IconName::ArrowUp),
                                            "",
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
                                        e.child(action_pill_icon(
                                            format!("inst-dn-{iid}"),
                                            Some(IconName::ArrowDown),
                                            "",
                                            false,
                                            false,
                                            palette,
                                            move |_, cx| {
                                                c_dn.reorder_service_instance(&iid_dn, 1);
                                                cx.refresh_windows();
                                            },
                                        ))
                                    })
                                    .child(action_pill_icon(
                                        format!("inst-exp-{iid}"),
                                        Some(if expanded {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        }),
                                        "",
                                        false,
                                        false,
                                        palette,
                                        move |window, cx| {
                                            let mut set = {
                                                let slot = read_recover(&exp_slot);
                                                slot.clone().unwrap_or_else(|| {
                                                    let mut s = std::collections::HashSet::new();
                                                    if !cur_exp.is_empty() {
                                                        s.insert(cur_exp.clone());
                                                    }
                                                    s
                                                })
                                            };
                                            if expanded {
                                                set.remove(&iid_exp);
                                            } else {
                                                set.clear();
                                                set.insert(iid_exp.clone());
                                                c_exp.settings.set_current_service_id(&iid_exp);
                                                let key = c_exp.settings.instance_api_key(&iid_exp);
                                                let model = c_exp.settings.instance_model_id(&iid_exp);
                                                let base = c_exp.settings.instance_base_url(&iid_exp);
                                                k_exp.update(cx, |s, c| s.set_value(key, window, c));
                                                m_exp.update(cx, |s, c| s.set_value(model, window, c));
                                                b_exp.update(cx, |s, c| s.set_value(base, window, c));
                                            }
                                            *write_recover(&exp_slot) = Some(set);
                                            cx.refresh_windows();
                                        },
                                    )),
                            ),
                    )
                    .when(expanded, |el| {
                        el.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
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
                                        .gap(px(8.0))
                                        .child(action_pill_icon(
                                            "save-provider-btn",
                                            Some(IconName::Save),
                                            "Save Credentials",
                                            true,
                                            false,
                                            palette,
                                            move |_, cx| {
                                                let key = k_ent.read(cx).value().to_string();
                                                let model = m_ent.read(cx).value().to_string();
                                                let base = b_ent.read(cx).value().to_string();
                                                c_save.settings.set_instance_api_key(&iid_save, key.trim());
                                                c_save.settings.set_instance_model_id(&iid_save, model.trim());
                                                c_save.settings.set_instance_base_url(&iid_save, base.trim());
                                                let _ = c_save.ui_tx.send(UiNotification::StatusMessage(
                                                    "Saved provider configuration".into(),
                                                ));
                                                cx.refresh_windows();
                                            },
                                        ))
                                        .child(action_pill_icon(
                                            "fetch-models-btn",
                                            Some(IconName::RefreshCw),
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
                                        .child(action_pill_icon(
                                            "remove-provider-btn",
                                            Some(IconName::Trash),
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
                                    let iid_pick = iid.clone();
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
            }))
            .child({
                let add_slot_toggle = inputs.provider_add_open.clone();
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(action_pill_icon(
                        "add-provider-btn",
                        Some(if add_open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        }),
                        "Add provider",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            let mut slot = write_recover(&add_slot_toggle);
                            *slot = !*slot;
                            drop(slot);
                            cx.refresh_windows();
                        },
                    ))
                    .when(add_open, |el| {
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
                                .children(all_defs.into_iter().map(|def| {
                                    let c_add = ctrl.clone();
                                    let sid = def.id;
                                    let k_add = inputs.provider_api_key.clone();
                                    let m_add = inputs.provider_model.clone();
                                    let b_add = inputs.provider_base_url.clone();
                                    let add_slot = inputs.provider_add_open.clone();
                                    let entry_label = if def.is_on_device {
                                        format!("+ {} (Local AI)", def.display_name)
                                    } else {
                                        format!("+ {}", def.display_name)
                                    };
                                    div()
                                        .id(SharedString::from(format!("add-svc-{sid}")))
                                        .cursor_pointer()
                                        .w_full()
                                        .px(px(10.0))
                                        .py(px(7.0))
                                        .rounded(px(GestuRadius::CONTROL))
                                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                        .text_size(px(12.5))
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .on_click(move |_, window, cx| {
                                            let new_inst = c_add.add_service_instance(sid);
                                            let mid = c_add.settings.instance_model_id(&new_inst.instance_id);
                                            k_add.update(cx, |s, c| s.set_value("", window, c));
                                            m_add.update(cx, |s, c| s.set_value(mid, window, c));
                                            b_add.update(cx, |s, c| s.set_value("", window, c));
                                            *write_recover(&add_slot) = false;
                                            cx.refresh_windows();
                                        })
                                        .child(entry_label)
                                })),
                        )
                    })
            })
        },
    )
}

fn render_local_models_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let models = ctrl.list_local_gguf_models();
    let cfg = ctrl.settings.local_engine_launch_config();
    let folders = ctrl.model_folders();
    let selected_path = ctrl.selected_local_model_path();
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
                        div()
                            .flex_1()
                            .child(card_header(
                                IconName::HardDrive,
                                &format!("Local Models ({})", models.len()),
                                Some("Finds local model folders in place"),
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
                    )),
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
                            // P1 FIX: Run multi-GB GGUF import off the GPUI UI thread!
                            .child(action_pill_icon(
                                "import-gguf-btn",
                                Some(IconName::Upload),
                                "Copy .gguf In...",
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
                            format!("{f}  Ã—"),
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
                        .child("No local models found yet. Add a folder such as E:\\Models â€” GGUF, Basalt (.basalt), and HF SafeTensors folders run directly in place."),
                )
            })
            .children(models.into_iter().map(|m| {
                let fmt = LocalModelFormat::from_str_lossy(&m.format);
                let fmt_tone = match fmt {
                    LocalModelFormat::Gguf => BadgeTone::Primary,
                    LocalModelFormat::Basalt => BadgeTone::Secondary,
                    LocalModelFormat::SafeTensors => BadgeTone::Info,
                };
                let is_sel = match (&selected_path, &m.file_path) {
                    (Some(sel), Some(p)) => {
                        std::fs::canonicalize(sel).ok() == std::fs::canonicalize(p).ok()
                    }
                    _ => cfg.selected_local_model_id == m.id,
                };
                let sibling_basalt = if fmt == LocalModelFormat::SafeTensors {
                    m.file_path.as_deref().and_then(find_sibling_basalt_pack)
                } else {
                    None
                };

                let path_sel = m.file_path.clone();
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
                    .map(|a| format!(" Â· {a}"))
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
                                        "{} Â· {}{arch_suffix}",
                                        m.file_name,
                                        format_bytes(m.size_bytes)
                                    )),
                            )
                            .when_some(sibling_basalt, |el, basalt_path| {
                                let bname = basalt_path
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("sibling .basalt");
                                el.child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(argb_to_hsla(palette.secondary))
                                        .child(format!(
                                            "Pairs with Basalt pack: {bname} (recommended on 12 GB GPUs)"
                                        )),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .flex_shrink_0()
                            .child(chip_pill(
                                format!("local-sel-{}", m.id),
                                if is_sel { "Selected" } else { "Select" },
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
                            ))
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

fn render_local_engines_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let status = ctrl.local_llama.status_snapshot();
    let cfg = ctrl.settings.local_engine_launch_config();
    let probe = get_or_refresh_probe(ctrl, inputs);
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
        .map(|t| format!(" Â· {:.1} tok/s", t.tokens_per_second))
        .unwrap_or_default();

    let ctx_presets: &[(i32, &str)] = &[
        (0, "Auto"),
        (8192, "8k"),
        (16384, "16k"),
        (24576, "24k"),
        (32768, "32k"),
        (49152, "49k"),
        (65536, "65k"),
        (131072, "128k"),
    ];
    let gpu_presets: &[(i32, &str)] = &[
        (99, "All GPU (99)"),
        (24, "Balanced (24)"),
        (0, "CPU Only"),
    ];
    let kv_presets: &[(&str, &str)] = &[
        (LocalEngineLaunchConfig::KV_QUANT_F16, "f16 (Uncompressed)"),
        (LocalEngineLaunchConfig::KV_QUANT_Q8_0, "q8_0 (Balanced)"),
        (LocalEngineLaunchConfig::KV_QUANT_Q4_0, "q4_0 (Low VRAM)"),
    ];
    let headroom_presets: &[(i32, &str)] = &[
        (512, "512 MB"),
        (1536, "1.5 GB"),
        (2048, "2 GB"),
        (4096, "4 GB"),
    ];
    let ram_cache_presets: &[(i32, &str)] = &[
        (0, "Off"),
        (4096, "4 GB"),
        (8192, "8 GB"),
        (12288, "12 GB"),
    ];
    let idle_presets: &[(i32, &str)] = &[
        (0, "Never"),
        (5, "5 min"),
        (15, "15 min"),
        (30, "30 min"),
        (60, "60 min"),
    ];

    let c_rescan = ctrl.clone();
    let probe_rescan = inputs.local_engine_probe.clone();

    let c_apply_llama = ctrl.clone();
    let c_unload = ctrl.clone();
    let exe_in = inputs.local_server_exe.clone();
    let url_in = inputs.local_external_url.clone();
    let probe_apply_llama = inputs.local_engine_probe.clone();

    let c_save_basalt = ctrl.clone();
    let basalt_in = inputs.basalt_exe_path.clone();
    let basalt_pick_in = inputs.basalt_exe_path.clone();
    let c_pick_basalt = ctrl.clone();
    let probe_basalt = inputs.local_engine_probe.clone();
    let probe_basalt_pick = inputs.local_engine_probe.clone();

    let c_save_st = ctrl.clone();
    let st_in = inputs.safetensors_runtime_cmd.clone();
    let probe_st = inputs.local_engine_probe.clone();

    let st_detected_label = match &probe.safetensors_runtime {
        Some(SafeTensorsRuntime::MistralRs(p)) => Some(format!("mistralrs-server ({})", p.display())),
        Some(SafeTensorsRuntime::Vllm(p)) => Some(format!("vLLM ({})", p.display())),
        Some(SafeTensorsRuntime::Sglang(p)) => Some(format!("SGLang ({})", p.display())),
        Some(SafeTensorsRuntime::Transformers(p)) => Some(format!("transformers ({})", p.display())),
        Some(SafeTensorsRuntime::CustomCommand(cmd)) => Some(format!("Custom: {cmd}")),
        None => None,
    };

    settings_card_with(
        palette,
        inputs.is_highlighted(card_ids::SERVICES_LOCAL_ENGINES),
        |card| {
            let engines_open = *read_recover(&inputs.local_engines_open);
            let engines_toggle = inputs.local_engines_open.clone();
            let card = card.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_start()
                    .justify_between()
                    .gap(px(10.0))
                    .child(card_header(
                        IconName::Cpu,
                        "Local Engines",
                        Some("Detected local runtimes"),
                        palette,
                    ))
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
            card
            // Live engine status strip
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
                    .gap(px(5.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.0))
                            .child(status_badge(state_label, None, state_tone, palette))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(format!(
                                        "Active: {} Â· Context: {} tok{timing_suffix}",
                                        status.active_model_id.as_deref().unwrap_or("None"),
                                        status.context_window_tokens
                                    )),
                            ),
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
            // Engine 1: llama-server.exe (GGUF)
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
                        "llama-server.exe (GGUF)",
                        probe
                            .llama_exe
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .as_deref(),
                        "Not found on PATH or default folders â€” set path or external loopback URL below.",
                        palette,
                    ))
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
                                        c_ctx.settings.set_local_engine_launch_config(&next);
                                        c_ctx.reload_local_llama_config();
                                        cx.refresh_windows();
                                    },
                                )
                            })),
                    )
                    .child(field_label("GPU Offload Layers:", palette))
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
                    .child({
                        let c_fa = ctrl.clone();
                        let fa = cfg.flash_attn;
                        toggle_row(
                            "gguf-flash-attn",
                            Some(IconName::Zap),
                            "Flash Attention",
                            "Reduces KV-cache memory usage and speeds up long context prefill on supported GPUs.",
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
                            "Keeps model weights fast on GPU while placing large 64kâ€“128k KV caches into system RAM.",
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
                                    cfg.vram_headroom_mb == mb,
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
                    .child(field_label("RAM Prompt Cache (--cache-ram):", palette))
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
                    .child(field_label("Custom llama-server.exe Path (optional):", palette))
                    .child(themed_input_box(
                        palette,
                        Input::new(&inputs.local_server_exe),
                    ))
                    .child(field_label("External Server URL (optional):", palette))
                    .child(themed_input_box(
                        palette,
                        Input::new(&inputs.local_external_url),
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
                            ))
                            .child(action_pill_icon(
                                "gguf-unload-btn",
                                Some(IconName::Square),
                                "Unload Active Model",
                                false,
                                true,
                                palette,
                                move |_, cx| {
                                    c_unload.unload_local_llama();
                                    let _ = c_unload.ui_tx.send(UiNotification::StatusMessage(
                                        "Unloaded local model".into(),
                                    ));
                                    cx.refresh_windows();
                                },
                            )),
                    ),
            )
            // Engine 2: Basalt / Adamant (basalt.exe)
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
                            .child("Runs packed .basalt models (such as Inkling-2-Mini NVFP4 with MoE RAM-tier offloading on Ampere/Ada/Blackwell GPUs)."),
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
                                            let _ = win_handle.update(cx, |_, window, cx| {
                                                basalt_pick_in.update(cx, |st, c| {
                                                    st.set_value(s.clone(), window, c)
                                                });
                                            });
                                            *write_recover(&probe_basalt_pick) = Some(
                                                LocalEngineProbeSnapshot::probe(&c_pick_basalt),
                                            );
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
                                    *write_recover(&probe_basalt) =
                                        Some(LocalEngineProbeSnapshot::probe(&c_save_basalt));
                                    let _ = c_save_basalt.ui_tx.send(
                                        UiNotification::StatusMessage(if val.is_empty() {
                                            "Cleared custom basalt.exe path (using auto-detect)".into()
                                        } else {
                                            format!("Saved basalt.exe path: {val}")
                                        }),
                                    );
                                    cx.refresh_windows();
                                },
                            )),
                    ),
            )
            // Engine 3: SafeTensors Runtime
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
                                    *write_recover(&probe_st) =
                                        Some(LocalEngineProbeSnapshot::probe(&c_save_st));
                                    let _ = c_save_st.ui_tx.send(
                                        UiNotification::StatusMessage(if val.is_empty() {
                                            "Cleared custom SafeTensors command (using auto-detect)".into()
                                        } else {
                                            format!("Saved SafeTensors runtime command: {val}")
                                        }),
                                    );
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
                                    .child("Standard HuggingFace SafeTensors folders (Llama, Qwen, Gemma, Mistral) run in-place via mistralrs-server.exe (auto-applies --isq Q4K when weights exceed VRAM) or any OpenAI-compatible runner (supports {model} and {port} placeholders). Custom looped architectures like Inkling-2-Mini automatically pair with their sibling .basalt pack via Basalt / Adamant."),
                            ),
                    ),
            )
        },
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

/// Gestu Pro: the only managed-AI option on desktop. The app itself is free with the user's own
/// API keys or local models; there is no free managed inference here.
fn render_free_and_pro_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    use crate::pro_checkout::ProBilling;

    let ent = ctrl.pro_manager.entitlement();
    let quota = ctrl.pro_manager.quota();
    let now = Utc::now().timestamp_millis();
    let is_pro_active = ent.allowed || ctrl.pro_manager.is_pro_features_unlocked(now);
    let line = hairline(palette);

    let c_claim = ctrl.clone();
    let c_refresh = ctrl.clone();
    let c_release = ctrl.clone();
    let k_input = inputs.pro_key.clone();

    let plan_tile = |billing: ProBilling, title: &'static str, note: &'static str, primary: bool| {
        let c_buy = ctrl.clone();
        div()
            .flex_1()
            .min_w(px(200.0))
            .p(px(14.0))
            .rounded(px(GestuRadius::CONTROL))
            .border_1()
            .border_color(if primary { argb_alpha(palette.primary, 0.6) } else { line })
            .bg(if primary {
                argb_alpha(palette.primary, 0.08)
            } else {
                argb_to_hsla(palette.surface_container)
            })
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(argb_to_hsla(palette.primary))
                    .child(billing.price_label()),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(note),
            )
            .child(div().pt(px(4.0)).child(action_pill_icon(
                SharedString::from(format!("pro-buy-{}", billing.plan_param())),
                Some(IconName::Sparkles),
                if primary { "Subscribe yearly" } else { "Subscribe monthly" },
                primary,
                false,
                palette,
                move |_, cx| {
                    c_buy.start_pro_checkout(billing);
                    cx.refresh_windows();
                },
            )))
    };

    let hl = inputs.is_highlighted(card_ids::SERVICES_PRO);
    let container = if is_pro_active {
        pro_glow_card_plate(palette)
    } else {
        crate::ui::tokens::card_plate(palette)
    };
    container
        .w_full()
        .min_w_0()
        .p(px(18.0))
        .when(hl, |d| d.border_2().border_color(argb_to_hsla(palette.primary)))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(card_header(
            IconName::Sparkles,
            "Gestu Pro",
            Some("Free with your keys; Pro adds managed AI"),
            palette,
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(status_badge(
                    if is_pro_active { "Pro active" } else { "Not subscribed" },
                    Some(if is_pro_active { IconName::CircleCheck } else { IconName::Key }),
                    if is_pro_active { BadgeTone::Ok } else { BadgeTone::Neutral },
                    palette,
                ))
                .when(is_pro_active, |row| {
                    row.child(
                        div()
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(format!(
                                "This month: {} of {} tokens used",
                                quota.used_tokens, quota.limit_tokens
                            )),
                    )
                }),
        )
        // The two ways to buy Pro; yearly first, it is the better deal.
        .when(!is_pro_active, |el| {
            el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(10.0))
                    .child(plan_tile(
                        ProBilling::Yearly,
                        "Pro Â· Yearly",
                        "Two months free compared with monthly.",
                        true,
                    ))
                    .child(plan_tile(
                        ProBilling::Monthly,
                        "Pro Â· Monthly",
                        "Cancel any time.",
                        false,
                    )),
            )
        })
        .child(
            div()
                .text_size(px(12.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(if is_pro_active {
                    "Moving to another PC? Release this seat first, then activate there."
                } else {
                    "Checkout opens in your browser. After paying, paste the activation code shown on the welcome page:"
                }),
        )
        .child(themed_input_box(palette, Input::new(&inputs.pro_key)))
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(action_pill_icon(
                    "pro-claim-btn",
                    Some(IconName::Key),
                    "Activate",
                    !is_pro_active,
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
                .when(is_pro_active, |row| {
                    row.child(action_pill_icon(
                        "pro-refresh-btn",
                        Some(IconName::RefreshCw),
                        "Refresh",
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
                                    Ok(()) => "Pro status refreshed".into(),
                                    Err(e) => format!("Refresh failed: {e}"),
                                };
                                let _ = c2.ui_tx.send(UiNotification::StatusMessage(msg));
                                let _ = c2.ui_tx.send(UiNotification::Refresh);
                            });
                        },
                    ))
                    .child(action_pill(
                        "pro-release-btn",
                        "Release this PC's seat",
                        false,
                        true,
                        palette,
                        move |_, _| {
                            let c2 = c_release.clone();
                            c_release.runtime.spawn(async move {
                                c2.pro_manager.release_seat().await;
                                let _ = c2.ui_tx.send(UiNotification::StatusMessage(
                                    "Released this PC's Pro seat".into(),
                                ));
                                let _ = c2.ui_tx.send(UiNotification::Refresh);
                            });
                        },
                    ))
                }),
        )
}

#[cfg(test)]
mod tests {
    #[test]
    fn services_editor_pins_add_provider_dropdown_and_no_think_chips() {
        let src = include_str!("sections_services.rs");
        assert!(src.contains("\"Add provider\""));
        let think_pat = ["Thi", "nk: {label}"].concat();
        assert!(!src.contains(&think_pat));
        let old_label = ["Add Provider (Local", " On-Device & Cloud):"].concat();
        assert!(!src.contains(&old_label));
    }
}