use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::Utc;
use gestu_llm::catalog::service_by_id;
use gestu_llm::stream::ThinkingDepth;
use gestu_storage::import_export::{ImportSection, export_to_json, import_from_json};
use gestu_storage::models::{CanvasBackground, McpServerConfig, McpTransportType, ThemeMode};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::state::{AppController, SettingsSection};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline, palette_for};

pub struct SettingsInputs {
    pub search: Entity<InputState>,
    pub provider_api_key: Entity<InputState>,
    pub provider_model: Entity<InputState>,
    pub provider_base_url: Entity<InputState>,
    pub pro_key: Entity<InputState>,
    pub soul_editor: Entity<InputState>,
    pub mcp_name: Entity<InputState>,
    pub mcp_url: Entity<InputState>,
    pub custom_primary: Entity<InputState>,
    pub custom_secondary: Entity<InputState>,
    pub custom_bg: Entity<InputState>,
}

pub fn render_settings(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    status_banner: Option<&str>,
    cx_app: &gpui_kit::App,
) -> impl IntoElement {
    let active_section = *ctrl.active_settings_section.read().expect("sec");
    let query = inputs.search.read(cx_app).value().trim().to_ascii_lowercase();
    let line = hairline(palette);

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_row()
        .bg(argb_to_hsla(palette.background))
        // Left Settings Rail
        .child(
            div()
                .w(px(212.0))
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
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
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
                        .children(
                            SettingsSection::ALL
                                .iter()
                                .filter(|(_, label)| {
                                    query.is_empty() || label.to_ascii_lowercase().contains(&query)
                                })
                                .map(|&(sec, label)| {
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
                                                if palette.dark { 0.15 } else { 0.13 },
                                            ))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .text_color(argb_to_hsla(palette.on_background));
                                    } else {
                                        row = row
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .hover(|s| {
                                                s.bg(argb_alpha(palette.on_background, 0.05))
                                            });
                                    }
                                    row.child(label)
                                }),
                        ),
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
                        .max_w(px(760.0))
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
                            SettingsSection::Providers => {
                                render_providers(ctrl, palette, inputs).into_any_element()
                            }
                            SettingsSection::ProLicence => {
                                render_pro(ctrl, palette, inputs).into_any_element()
                            }
                            SettingsSection::SoulMemory => {
                                render_soul_memory(ctrl, palette, inputs).into_any_element()
                            }
                            SettingsSection::ToolsPermissions => {
                                render_tools_permissions(ctrl, palette).into_any_element()
                            }
                            SettingsSection::McpServers => {
                                render_mcp(ctrl, palette, inputs).into_any_element()
                            }
                            SettingsSection::Automation => {
                                render_automation(ctrl, palette).into_any_element()
                            }
                            SettingsSection::AppearanceData => {
                                render_appearance(ctrl, palette, inputs).into_any_element()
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

fn chip_pill(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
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
            .font_weight(gpui_kit::FontWeight::MEDIUM)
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
    on_click: impl Fn(&mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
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
            gpui_kit::FontWeight::SEMIBOLD
        } else {
            gpui_kit::FontWeight::MEDIUM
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

fn render_providers(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let instances = ctrl.settings.configured_service_instances();
    let cur_id = ctrl.settings.current_service_id();
    let active_inst = ctrl.active_service_instance();
    let all_defs = ctrl.all_provider_defs();

    let ctrl_save = ctrl.clone();
    let k_ent = inputs.provider_api_key.clone();
    let m_ent = inputs.provider_model.clone();
    let b_ent = inputs.provider_base_url.clone();
    let line = hairline(palette);

    section_card(palette)
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("Configured providers & fallback pool"),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(instances.iter().map(|inst| {
                    let iid = inst.instance_id.clone();
                    let sid = inst.service_id.clone();
                    let is_active = iid == cur_id;
                    let c_sel = ctrl.clone();
                    let k_load = inputs.provider_api_key.clone();
                    let m_load = inputs.provider_model.clone();
                    let b_load = inputs.provider_base_url.clone();
                    let label = format!("{} ({})", service_by_id(&sid).display_name, iid);
                    chip_pill(
                        format!("inst-sel-{iid}"),
                        label,
                        is_active,
                        palette,
                        move |window, cx| {
                            c_sel.settings.set_current_service_id(&iid);
                            let key = c_sel.settings.instance_api_key(&iid);
                            let model = c_sel.settings.instance_model_id(&iid);
                            let base = c_sel.settings.instance_base_url(&iid);
                            k_load.update(cx, |s, c| s.set_value(key, window, c));
                            m_load.update(cx, |s, c| s.set_value(model, window, c));
                            b_load.update(cx, |s, c| s.set_value(base, window, c));
                            cx.refresh_windows();
                        },
                    )
                })),
        )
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
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.primary))
                            .child(format!(
                                "Active slot: {} ({iid})",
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
                                "Save credentials",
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
                                    let _ = ctrl_save.ui_tx.send(
                                        crate::state::UiNotification::StatusMessage(
                                            "Saved provider configuration".into(),
                                        ),
                                    );
                                    cx.refresh_windows();
                                },
                            ))
                            .child(action_pill(
                                "fetch-models-btn",
                                "Fetch models",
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
        .child(
            div()
                .pt(px(4.0))
                .text_size(px(13.5))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("Add provider"),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(6.0))
                .children(all_defs.into_iter().filter(|d| !d.is_on_device).map(|def| {
                    let c_add = ctrl.clone();
                    let sid = def.id;
                    let k_add = inputs.provider_api_key.clone();
                    let m_add = inputs.provider_model.clone();
                    let b_add = inputs.provider_base_url.clone();
                    chip_pill(
                        format!("add-svc-{sid}"),
                        format!("+ {}", def.display_name),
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

fn render_pro(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let ent = ctrl.pro_manager.entitlement();
    let quota = ctrl.pro_manager.quota();
    let now = Utc::now().timestamp_millis();
    let local_lic = ctrl.pro_manager.local_licence_state(now);

    let c_claim = ctrl.clone();
    let c_refresh = ctrl.clone();
    let c_release = ctrl.clone();
    let k_input = inputs.pro_key.clone();

    section_card(palette)
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("Gestu Pro & licence activation"),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(format!(
                    "Managed status: {} ({:?}) · Quota: {} / {} tokens · Offline key: {:?}",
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
                    "Activate / claim",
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
                            let _ = c2
                                .ui_tx
                                .send(crate::state::UiNotification::StatusMessage(msg));
                            let _ = c2.ui_tx.send(crate::state::UiNotification::Refresh);
                        });
                    },
                ))
                .child(action_pill(
                    "pro-refresh-btn",
                    "Refresh seat",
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
                            let _ = c2
                                .ui_tx
                                .send(crate::state::UiNotification::StatusMessage(msg));
                            let _ = c2.ui_tx.send(crate::state::UiNotification::Refresh);
                        });
                    },
                ))
                .child(action_pill(
                    "pro-release-btn",
                    "Release seat",
                    false,
                    true,
                    palette,
                    move |_, _| {
                        let c2 = c_release.clone();
                        c_release.runtime.spawn(async move {
                            c2.pro_manager.release_seat().await;
                            let _ = c2.ui_tx.send(crate::state::UiNotification::StatusMessage(
                                "Released device seat".into(),
                            ));
                            let _ = c2.ui_tx.send(crate::state::UiNotification::Refresh);
                        });
                    },
                )),
        )
}

fn render_soul_memory(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let memories = ctrl.memory_store.get_all_memories();
    let evicted = ctrl.memory_store.get_evicted_memories();
    let c_save = ctrl.clone();
    let s_input = inputs.soul_editor.clone();
    let line = hairline(palette);

    section_card(palette)
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("Soul & persistent memory"),
        )
        .child(themed_input_box(palette, Input::new(&inputs.soul_editor)))
        .child(
            div().flex().flex_row().child(action_pill(
                "save-soul-btn",
                "Save soul prompt",
                true,
                false,
                palette,
                move |_, cx| {
                    let val = s_input.read(cx).value().to_string();
                    c_save.settings.set_soul_text(&val);
                    let _ = c_save
                        .ui_tx
                        .send(crate::state::UiNotification::StatusMessage("Soul saved".into()));
                },
            )),
        )
        .child(
            div()
                .pt(px(4.0))
                .text_size(px(13.5))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.primary))
                .child(format!(
                    "Active memories ({} / 50) · Evicted: {}",
                    memories.len(),
                    evicted.len()
                )),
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
        }))
}

fn render_tools_permissions(ctrl: &Arc<AppController>, palette: &GestuPalette) -> gpui_kit::Div {
    let folders = ctrl.settings.shared_folders();
    let confirm_dest = ctrl.settings.confirm_destructive_actions();
    let full_access = ctrl.settings.is_full_access_mode();
    let root_enabled = ctrl.settings.is_root_access_enabled();
    let trust = ctrl.trust_ledger.entries();
    let line = hairline(palette);

    let c_add_folder = ctrl.clone();
    let c_dest = ctrl.clone();
    let c_full = ctrl.clone();
    let c_root = ctrl.clone();

    section_card(palette)
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("Shared folders, safety gates & trust ledger"),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(action_pill(
                    "add-shared-folder",
                    "+ Add shared folder",
                    true,
                    false,
                    palette,
                    move |_, _| {
                        if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                            c_add_folder.add_shared_folder(folder.display().to_string());
                        }
                    },
                ))
                .child(chip_pill(
                    "toggle-confirm-dest",
                    format!("Confirm destructive: {}", if confirm_dest { "ON" } else { "OFF" }),
                    confirm_dest,
                    palette,
                    move |_, cx| {
                        c_dest.settings.set_confirm_destructive_actions(!confirm_dest);
                        cx.refresh_windows();
                    },
                ))
                .child(chip_pill(
                    "toggle-full-access",
                    format!("Full access (turbo): {}", if full_access { "ON" } else { "OFF" }),
                    full_access,
                    palette,
                    move |_, cx| {
                        c_full.settings.set_full_access_mode(!full_access);
                        cx.refresh_windows();
                    },
                ))
                .child(chip_pill(
                    "toggle-root-access",
                    format!("Admin shell: {}", if root_enabled { "ON" } else { "OFF" }),
                    root_enabled,
                    palette,
                    move |_, cx| {
                        c_root.settings.set_root_access_enabled(!root_enabled);
                        cx.refresh_windows();
                    },
                )),
        )
        .children(folders.into_iter().enumerate().map(|(i, f)| {
            let c_rem = ctrl.clone();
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
                        .font_family("JetBrains Mono")
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(f.path),
                )
                .child(action_pill(
                    format!("rem-sf-{i}"),
                    "Remove",
                    false,
                    true,
                    palette,
                    move |_, cx| {
                        c_rem.remove_shared_folder(i);
                        cx.refresh_windows();
                    },
                ))
        }))
        .child(
            div()
                .pt(px(4.0))
                .text_size(px(13.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.primary))
                .child(format!("Recent tool audit ({} events)", trust.len())),
        )
        .children(trust.into_iter().take(10).map(|t| {
            div()
                .w_full()
                .min_w_0()
                .text_size(px(11.5))
                .font_family("JetBrains Mono")
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(format!("{} -> {} ({})", t.label, t.outcome, t.trigger))
        }))
}

fn render_mcp(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let servers = ctrl.settings.mcp_servers();
    let presets = ctrl.popular_mcp_list();
    let statuses = ctrl.mcp_statuses.read().expect("mcp status").clone();
    let line = hairline(palette);

    let c_add = ctrl.clone();
    let c_imp = ctrl.clone();
    let c_sync = ctrl.clone();
    let n_in = inputs.mcp_name.clone();
    let u_in = inputs.mcp_url.clone();

    section_card(palette)
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("MCP servers (HTTP + Stdio)"),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(div().w(px(180.0)).child(themed_input_box(
                    palette,
                    Input::new(&inputs.mcp_name),
                )))
                .child(div().flex_1().min_w(px(200.0)).child(themed_input_box(
                    palette,
                    Input::new(&inputs.mcp_url),
                )))
                .child(action_pill(
                    "add-mcp-btn",
                    "Add HTTP",
                    true,
                    false,
                    palette,
                    move |window, cx| {
                        let name = n_in.read(cx).value().trim().to_string();
                        let url = u_in.read(cx).value().trim().to_string();
                        if !name.is_empty() && !url.is_empty() {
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
                        let _ = c_imp.ui_tx.send(crate::state::UiNotification::StatusMessage(
                            format!("Imported {n} MCP server(s) from Claude Desktop"),
                        ));
                        cx.refresh_windows();
                    },
                ))
                .child(action_pill(
                    "sync-mcp-btn",
                    "Sync all",
                    false,
                    false,
                    palette,
                    move |_, _| {
                        c_sync.sync_mcp_servers();
                    },
                )),
        )
        .children(servers.into_iter().map(|s| {
            let sid = s.id.clone();
            let st = statuses.get(&sid).cloned();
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
                        .child(format!("{} ({}) · {:?}", s.name, s.display_target(), st)),
                )
                .child(action_pill(
                    format!("rem-mcp-{}", s.id),
                    "Remove",
                    false,
                    true,
                    palette,
                    move |_, _| {
                        c_del.remove_mcp_server(&sid, c_del.clone());
                    },
                ))
        }))
        .child(
            div()
                .pt(px(4.0))
                .text_size(px(13.5))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.primary))
                .child("One-click popular presets"),
        )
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
}

fn render_automation(ctrl: &Arc<AppController>, palette: &GestuPalette) -> gpui_kit::Div {
    let tasks = ctrl.task_store.list_tasks();
    let hb = ctrl.heartbeat_store.config();
    let sched_enabled = ctrl.settings.is_scheduling_enabled();
    let c_sched = ctrl.clone();
    let c_hb = ctrl.clone();
    let line = hairline(palette);

    section_card(palette)
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("Scheduled tasks & heartbeat"),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(chip_pill(
                    "toggle-sched-btn",
                    format!("Scheduling tools: {}", if sched_enabled { "ON" } else { "OFF" }),
                    sched_enabled,
                    palette,
                    move |_, cx| {
                        c_sched.settings.set_scheduling_enabled(!sched_enabled);
                        cx.refresh_windows();
                    },
                ))
                .child(chip_pill(
                    "toggle-hb-btn",
                    format!(
                        "Heartbeat: {} ({} min, {}:00–{}:00)",
                        if hb.enabled { "ON" } else { "OFF" },
                        hb.interval_minutes,
                        hb.active_hours_start,
                        hb.active_hours_end
                    ),
                    hb.enabled,
                    palette,
                    move |_, cx| {
                        let mut next = hb.clone();
                        next.enabled = !next.enabled;
                        c_hb.heartbeat_store.set_config(&next);
                        cx.refresh_windows();
                    },
                )),
        )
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
        }))
}

fn render_appearance(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> gpui_kit::Div {
    let cur_theme = ctrl.settings.theme_mode();
    let cur_canvas = ctrl.settings.canvas_background();
    let autostart = ctrl.is_auto_start_enabled();

    let c_auto = ctrl.clone();
    let c_custom = ctrl.clone();
    let c_exp = ctrl.clone();
    let c_imp = ctrl.clone();
    let p_in = inputs.custom_primary.clone();
    let s_in = inputs.custom_secondary.clone();
    let b_in = inputs.custom_bg.clone();

    section_card(palette)
        .child(
            div()
                .text_size(px(16.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child("Appearance & backup"),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child("Themes (17)"),
        )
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
                        "#64B2FF",
                        "#7CE8B4",
                        "#10131A",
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
                            let _ = c_t
                                .ui_tx
                                .send(crate::state::UiNotification::ThemeChanged);
                            cx.refresh_windows();
                        });
                    if active {
                        pill = pill
                            .bg(argb_to_hsla(palette.primary_container))
                            .border_color(argb_alpha(palette.primary, 0.55))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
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
                    .child(mode.display_name())
                })),
        )
        .child(
            div()
                .pt(px(4.0))
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child("Canvas background (7)"),
        )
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
                            let _ = c_b
                                .ui_tx
                                .send(crate::state::UiNotification::ThemeChanged);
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
                .child(div().w(px(120.0)).child(themed_input_box(
                    palette,
                    Input::new(&inputs.custom_primary),
                )))
                .child(div().w(px(120.0)).child(themed_input_box(
                    palette,
                    Input::new(&inputs.custom_secondary),
                )))
                .child(div().w(px(120.0)).child(themed_input_box(
                    palette,
                    Input::new(&inputs.custom_bg),
                )))
                .child(action_pill(
                    "apply-custom-theme",
                    "Apply custom hex",
                    false,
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
                        let _ = c_custom
                            .ui_tx
                            .send(crate::state::UiNotification::ThemeChanged);
                        cx.refresh_windows();
                    },
                )),
        )
        .child(
            div()
                .pt(px(6.0))
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(8.0))
                .child(chip_pill(
                    "toggle-autostart-btn",
                    format!("Start with Windows: {}", if autostart { "ON" } else { "OFF" }),
                    autostart,
                    palette,
                    move |_, cx| {
                        let msg = match c_auto.toggle_auto_start(!autostart) {
                            Ok(()) => "Updated Windows startup entry".into(),
                            Err(e) => format!("Startup update failed: {e}"),
                        };
                        let _ = c_auto
                            .ui_tx
                            .send(crate::state::UiNotification::StatusMessage(msg));
                        cx.refresh_windows();
                    },
                ))
                .child(action_pill(
                    "export-json-btn",
                    "Export backup JSON",
                    false,
                    false,
                    palette,
                    move |_, _| {
                        let all_sections: BTreeSet<ImportSection> =
                            ImportSection::ALL.iter().copied().collect();
                        if let Some(path) = rfd::FileDialog::new()
                            .set_file_name("gestu-backup.json")
                            .save_file()
                            && let Ok(json) = export_to_json(
                                &c_exp.settings,
                                Some(c_exp.conversations_db.as_ref()),
                                &all_sections,
                            )
                            && let Ok(pretty) = serde_json::to_string_pretty(&json)
                        {
                            let _ = std::fs::write(path, pretty);
                        }
                    },
                ))
                .child(action_pill(
                    "import-json-btn",
                    "Import backup JSON",
                    false,
                    false,
                    palette,
                    move |_, _| {
                        let all_sections: BTreeSet<ImportSection> =
                            ImportSection::ALL.iter().copied().collect();
                        if let Some(path) = rfd::FileDialog::new().pick_file()
                            && let Ok(raw) = std::fs::read_to_string(path)
                            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                        {
                            let _ = import_from_json(
                                &c_imp.settings,
                                Some(c_imp.conversations_db.as_ref()),
                                &val,
                                &all_sections,
                            );
                            let _ = c_imp
                                .ui_tx
                                .send(crate::state::UiNotification::ThemeChanged);
                        }
                    },
                )),
        )
}
