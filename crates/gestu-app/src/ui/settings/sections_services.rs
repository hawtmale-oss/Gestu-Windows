//! Settings Section 3: Services (Cloud Providers, API Keys, Free Managed Cloud & Pro Licence).

use std::sync::Arc;

use chrono::Utc;
use gestu_llm::catalog::service_by_id;
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    Div, FontWeight, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder as _, px,
};

use crate::icons::IconName;
use crate::state::{AppController, SettingsSection, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::turn_runtime::{read_recover, write_recover};
use crate::ui::tokens::{
    GestuRadius, page_header, pill_switch, pro_glow_card_plate,
};

use super::SettingsInputs;
use super::components::{
    BadgeTone, action_pill, action_pill_icon, card_header, chip_pill,
    settings_card_with, status_badge, themed_input_box,
};
use super::rail::section_meta;
use super::search::card_ids;

pub fn render_services(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let meta = section_meta(SettingsSection::Services);
    let first_card = read_recover(&inputs.highlighted_card).clone().map(|(id, _)| id);
    let api_first = first_card.as_deref() == Some(card_ids::SERVICES_PROVIDERS);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(page_header(meta.label, meta.page_subtitle, palette))
        .when(api_first, |el| el.child(render_providers_card(ctrl, palette, inputs)))
        .child(render_free_and_pro_card(ctrl, palette, inputs))
        .when(!api_first, |el| el.child(render_providers_card(ctrl, palette, inputs)))
}

fn render_providers_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let instances: Vec<_> = ctrl.settings.configured_service_instances().into_iter()
        .filter(|i| !ctrl.free_cloud.is_managed_instance(&i.instance_id)
            && i.instance_id != gestu_llm::pro::PAID_MANAGED_INSTANCE_ID
            && !service_by_id(&i.service_id).is_on_device
            && gestu_llm::subscription_auth::subscription_instance_display_name(&i.instance_id)
                .is_none())
        .collect();
    let cur_id = ctrl.settings.current_service_id();
    let all_defs: Vec<_> = ctrl.all_provider_defs().into_iter()
        .filter(|d| !d.is_on_device)
        .collect();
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
                "Your API keys and providers",
                Some("Choose a provider and save your API key. Your provider bills you directly."),
                palette,
            ))
            .when(instances.is_empty(), |el| {
                el.child(
                    div()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Add your own API provider here, or configure on-device models in Local AI."),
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
                                    let expanded = inputs.provider_expanded.clone();
                                    let entry_label = format!("+ {}", def.display_name);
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
                                            *write_recover(&expanded) = None;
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


/// The managed route is separate from the editable provider list.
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
    let unlock = ent.allowed && ent.plan == gestu_llm::pro::ProPlan::Unlock;
    let paid_cloud = ent.allowed && !unlock && !ctrl.settings.total_privacy_mode()
        && !ctrl.pro_manager.virtual_key().is_empty();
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
                if primary { "Subscribe monthly" } else { "Get Pro Unlock" },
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
            "Gestu plans",
            Some("Free includes local AI and your own API keys. Prices in USD."),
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
                    if unlock { "Pro Unlock" } else if is_pro_active { "Pro active" } else { "Free" },
                    Some(if is_pro_active { IconName::CircleCheck } else { IconName::Key }),
                    if is_pro_active { BadgeTone::Ok } else { BadgeTone::Neutral },
                    palette,
                ))
                .when(paid_cloud, |row| {
                    let c = ctrl.clone();
                    let active = ctrl.settings.current_service_id() == gestu_llm::pro::PAID_MANAGED_INSTANCE_ID;
                    row.child(chip_pill("select-paid-cloud",
                        if active { "Using managed AI" } else { "Use managed AI" },
                        active, palette, move |_, cx| {
                            if c.pro_manager.select_paid_cloud() {
                                cx.refresh_windows();
                            } else {
                                let _ = c.ui_tx.send(UiNotification::StatusMessage("Managed AI is unavailable. Check your plan and privacy settings.".into()));
                            }
                        }))
                })
                .when(paid_cloud, |row| {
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
        .child({
            let c = ctrl.clone();
            let private = ctrl.settings.total_privacy_mode();
            let available = !private && ctrl.free_cloud.trial_remaining().is_ok_and(|n| n > 0);
            let selected = available && ctrl.free_cloud.check_trial().is_ok();
            let label = if private { "Total Privacy keeps remote services off.".to_owned() }
                else if !available { format!("{} · Choose local AI, your own key or monthly Pro.", ctrl.free_cloud.trial_label()) }
                else { format!("{} · One time only. No monthly reset.", ctrl.free_cloud.trial_label()) };
            div().flex().flex_row().flex_wrap().items_center().gap(px(10.0))
                .when(available, |row| row.child(chip_pill("select-gestu-free",
                    if selected { "Using cloud trial" } else { "Try Gestu Cloud" },
                    selected, palette, move |_, cx| {
                        c.select_trial();
                        cx.refresh_windows();
                    })))
                .child(div().flex_1().min_w(px(180.0)).text_size(px(12.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant)).child(label))
        })
        .when(!is_pro_active, |el| {
            el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(10.0))
                    .child(plan_tile(
                        ProBilling::Monthly,
                        "Pro",
                        "Advanced tools, unlimited schedules and a monthly cloud allowance.",
                        true,
                    ))
                    .child(plan_tile(
                        ProBilling::Unlock,
                        "Pro Unlock",
                        "Advanced tools and unlimited schedules. No recurring cloud allowance.",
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
