//! Settings Section 3: Services (Cloud Providers, API Keys, Free Managed Cloud & Pro Licence).

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, RwLock},
};

use crate::provider::ProviderDraft;
use gestu_llm::catalog::{ApiProtocol, RemoteModelInfo};
use gestu_storage::models::ServiceInstance;
use gpui_kit::{App, AppContext as _, Entity, Window, component::input::InputState};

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
use crate::ui::tokens::{GestuRadius, page_header, pill_switch, pro_glow_card_plate};

use super::SettingsInputs;
use super::components::{
    BadgeTone, action_pill, action_pill_icon, card_header, chip_pill, settings_card_with,
    status_badge, themed_input_box,
};
use super::rail::section_meta;
use super::search::card_ids;

#[derive(Default)]
struct ModelResults {
    generation: u64,
    models: Vec<RemoteModelInfo>,
}

impl ModelResults {
    fn invalidate(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.models.clear();
        self.generation
    }

    fn publish(&mut self, request: u64, models: Vec<RemoteModelInfo>) -> bool {
        if request != self.generation {
            return false;
        }
        self.models = models;
        true
    }
}

#[cfg(test)]
mod model_result_tests {
    use super::*;
    fn list(id: &str) -> Vec<RemoteModelInfo> {
        vec![RemoteModelInfo {
            id: id.into(),
            subtitle: String::new(),
        }]
    }

    #[test]
    fn edited_fields_discard_inflight_and_cached_model_lists() {
        let mut state = ModelResults::default();
        let first = state.invalidate();
        assert!(state.publish(first, list("previous")));
        state.invalidate();
        assert!(state.models.is_empty());
        assert!(!state.publish(first, list("stale")));
    }

    #[test]
    fn earlier_model_request_cannot_replace_a_newer_response() {
        let mut state = ModelResults::default();
        let first = state.invalidate();
        let second = state.invalidate();
        assert!(state.publish(second, list("new")));
        assert!(!state.publish(first, list("old")));
        assert_eq!(state.models[0].id, "new");
    }
}

/// A fresh set of input entities isolates undo history, mask state and in-flight results.
struct Editor {
    draft: ProviderDraft,
    key: Entity<InputState>,
    model: Entity<InputState>,
    base: Entity<InputState>,
    models: Arc<RwLock<ModelResults>>,
    _changes: Vec<gpui_kit::Subscription>,
}

impl Editor {
    fn snapshot(&self, cx: &App) -> ProviderDraft {
        let mut draft = self.draft.clone();
        draft.fields.api_key = self.key.read(cx).value().trim().to_string();
        draft.fields.model_id = self.model.read(cx).value().trim().to_string();
        draft.fields.base_url = self.base.read(cx).value().trim().to_string();
        draft
    }
}

#[derive(Default)]
struct Selection {
    selected: Option<String>,
    editor: Option<Rc<Editor>>,
}

#[derive(Clone, Default)]
pub(super) struct ProviderSlot(Rc<RefCell<Selection>>);

impl ProviderSlot {
    pub(super) fn sync(&self, ctrl: &AppController, window: &mut Window, cx: &mut App) {
        let selected = ctrl.settings.current_service_id();
        let state = self.0.borrow();
        if state.selected.as_ref() == Some(&selected)
            && state
                .editor
                .as_ref()
                .is_none_or(|e| e.draft.current(&ctrl.settings))
        {
            return;
        }
        drop(state);
        let draft = ctrl
            .settings
            .configured_service_instances()
            .iter()
            .find(|i| i.instance_id == selected && editable(ctrl, i))
            .map(|i| ProviderDraft::saved(&ctrl.settings, i));
        self.open(ctrl, draft, window, cx);
    }

    pub(super) fn reveal(&self, ctrl: &AppController, id: &str, window: &mut Window, cx: &mut App) {
        if let Some(i) = ctrl
            .settings
            .configured_service_instances()
            .iter()
            .find(|i| i.instance_id == id && editable(ctrl, i))
        {
            self.open(
                ctrl,
                Some(ProviderDraft::saved(&ctrl.settings, i)),
                window,
                cx,
            );
        }
    }

    pub(super) fn start(
        &self,
        ctrl: &AppController,
        service: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let draft = ctrl
            .settings
            .configured_service_instances()
            .iter()
            .find(|i| i.service_id == service && editable(ctrl, i))
            .map(|i| ProviderDraft::saved(&ctrl.settings, i))
            .unwrap_or_else(|| ProviderDraft::stage(&ctrl.settings, service));
        self.open(ctrl, Some(draft), window, cx);
    }

    fn open(
        &self,
        ctrl: &AppController,
        draft: Option<ProviderDraft>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let editor = draft.map(|draft| {
            let svc = service_by_id(&draft.instance.service_id);
            let cli = svc.protocol == ApiProtocol::CliAgent;
            let key = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(draft.fields.api_key.clone())
                    .masked(true)
                    .placeholder(if svc.requires_api_key {
                        "API key"
                    } else {
                        "API key (optional)"
                    })
            });
            let model = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(draft.fields.model_id.clone())
                    .placeholder("Model ID")
            });
            let base = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(draft.fields.base_url.clone())
                    .placeholder(if cli {
                        "CLI command"
                    } else {
                        "Custom base URL (optional)"
                    })
            });
            let models = Arc::new(RwLock::new(ModelResults::default()));
            let changes = [&key, &model, &base]
                .into_iter()
                .map(|input| {
                    use gpui_kit::component::input::InputEvent;
                    let results = models.clone();
                    cx.subscribe(input, move |_, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            write_recover(&results).invalidate();
                            cx.refresh_windows();
                        }
                    })
                })
                .collect();
            Rc::new(Editor {
                key,
                model,
                base,
                draft,
                models,
                _changes: changes,
            })
        });
        *self.0.borrow_mut() = Selection {
            selected: Some(ctrl.settings.current_service_id()),
            editor,
        };
    }

    fn owns(&self, editor: &Rc<Editor>) -> bool {
        self.0
            .borrow()
            .editor
            .as_ref()
            .is_some_and(|open| Rc::ptr_eq(open, editor))
    }
}

fn editable(ctrl: &AppController, i: &ServiceInstance) -> bool {
    !ctrl.free_cloud.is_managed_instance(&i.instance_id)
        && i.instance_id != gestu_llm::pro::PAID_MANAGED_INSTANCE_ID
        && !service_by_id(&i.service_id).is_on_device
        && gestu_llm::subscription_auth::subscription_instance_display_name(&i.instance_id)
            .is_none()
}

fn render_editor(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    slot: &ProviderSlot,
    editor: &Rc<Editor>,
) -> Div {
    let svc = service_by_id(&editor.draft.instance.service_id);
    let cli = svc.protocol == ApiProtocol::CliAgent;
    let (save, fetch, cancel, delete) = (ctrl.clone(), ctrl.clone(), ctrl.clone(), ctrl.clone());
    let (s, f, c, d) = (slot.clone(), slot.clone(), slot.clone(), slot.clone());
    let (saving, fetching, cancelling, deleting) = (
        editor.clone(),
        editor.clone(),
        editor.clone(),
        editor.clone(),
    );
    let models = read_recover(&editor.models).models.clone();
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .when(editor.draft.staged, |el| {
            el.child(format!("Set up {}", svc.display_name))
        })
        .when(!cli, |el| {
            el.child(themed_input_box(
                palette,
                Input::new(&editor.key).mask_toggle(),
            ))
        })
        .child(themed_input_box(palette, Input::new(&editor.model)))
        .child(themed_input_box(palette, Input::new(&editor.base)))
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .child(action_pill_icon(
                    "save-provider-btn",
                    Some(IconName::Save),
                    if editor.draft.staged {
                        "Save and use"
                    } else {
                        "Save changes"
                    },
                    true,
                    false,
                    palette,
                    move |window, cx| {
                        if !s.owns(&saving) {
                            return;
                        }
                        let draft = saving.snapshot(cx);
                        let message = match draft.save(&save.settings) {
                            Ok(()) => {
                                s.open(&save, None, window, cx);
                                if draft.instance.instance_id == save.settings.current_service_id()
                                {
                                    save.chat_model_changed();
                                }
                                "Provider saved."
                            }
                            Err(reason) => reason,
                        };
                        let _ = save
                            .ui_tx
                            .send(UiNotification::StatusMessage(message.into()));
                        cx.refresh_windows();
                    },
                ))
                .when(!cli, |el| {
                    el.child(action_pill_icon(
                        "fetch-models-btn",
                        Some(IconName::RefreshCw),
                        "Fetch models",
                        false,
                        false,
                        palette,
                        move |_, cx| {
                            if !f.owns(&fetching) {
                                return;
                            }
                            let draft = fetching.snapshot(cx);
                            let request = write_recover(&fetching.models).invalidate();
                            cx.refresh_windows();
                            let models = Arc::downgrade(&fetching.models);
                            let tx = fetch.ui_tx.clone();
                            let settings = fetch.settings.clone();
                            fetch.runtime.spawn(async move {
                                if !models
                                    .upgrade()
                                    .is_some_and(|state| read_recover(&state).generation == request)
                                {
                                    return;
                                }
                                let result = draft.discover(&settings).await;
                                let Some(models) = models.upgrade() else {
                                    return;
                                };
                                if !draft.current(&settings) {
                                    return;
                                }
                                let mut results = write_recover(&models);
                                let message = match result {
                                    Ok(list) => {
                                        if !results.publish(request, list) {
                                            return;
                                        }
                                        "Choose a model, then save your changes."
                                    }
                                    Err(reason) if results.generation == request => reason,
                                    Err(_) => return,
                                };
                                drop(results);
                                let _ = tx.send(UiNotification::StatusMessage(message.into()));
                                let _ = tx.send(UiNotification::Refresh);
                            });
                        },
                    ))
                })
                .child(action_pill(
                    "cancel-provider-btn",
                    "Cancel",
                    false,
                    false,
                    palette,
                    move |window, cx| {
                        if c.owns(&cancelling) {
                            c.open(&cancel, None, window, cx);
                            cx.refresh_windows();
                        }
                    },
                ))
                .when(!editor.draft.staged, |el| {
                    el.child(action_pill_icon(
                        "remove-provider-btn",
                        Some(IconName::Trash),
                        "Remove",
                        false,
                        true,
                        palette,
                        move |window, cx| {
                            if d.owns(&deleting) && deleting.draft.current(&delete.settings) {
                                delete
                                    .remove_service_instance(&deleting.draft.instance.instance_id);
                                d.open(&delete, None, window, cx);
                                cx.refresh_windows();
                            }
                        },
                    ))
                }),
        )
        .when(!models.is_empty(), |el| {
            el.child(div().flex().flex_wrap().gap(px(5.0)).children(
                models.into_iter().take(18).map(|model| {
                    let input = editor.model.clone();
                    let id = model.id;
                    chip_pill(
                        format!("mdl-{id}"),
                        id.clone(),
                        false,
                        palette,
                        move |window, cx| {
                            input.update(cx, |s, c| s.set_value(id.clone(), window, c));
                            cx.refresh_windows();
                        },
                    )
                }),
            ))
        })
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
        .child(render_providers_card(ctrl, palette, inputs))
        .child(render_free_and_pro_card(ctrl, palette, inputs))
}

fn render_providers_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    let instances: Vec<_> = ctrl
        .settings
        .configured_service_instances()
        .into_iter()
        .filter(|i| editable(ctrl, i))
        .collect();
    let cur_id = ctrl
        .active_service_instance()
        .map(|i| i.instance_id)
        .unwrap_or_default();
    let all_defs: Vec<_> = ctrl
        .all_provider_defs()
        .into_iter()
        .filter(|d| !d.is_on_device)
        .collect();
    let total_instances = instances.len();
    let line = hairline(palette);
    let add_open = *read_recover(&inputs.provider_add_open);
    let editor = inputs.provider.0.borrow().editor.clone();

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
                let open = editor.as_ref().filter(|e| !e.draft.staged && e.draft.instance == inst);
                let expanded = open.is_some();
                let enabled = ctrl.settings.service_instance_enabled(&iid);
                let model_eff = ctrl.settings.instance_effective_model_id(&iid);
                let label = format!(
                    "{}. {} ({}){}",
                    idx + 1,
                    service_by_id(&sid).display_name,
                    if model_eff.is_empty() {
                        iid.as_str()
                    } else {
                        model_eff.as_str()
                    },
                    if !enabled { " · Disabled" } else if !ctrl.can_select_provider(&inst) { " · Setup needed" } else { "" }
                );
                let c_sel = ctrl.clone();
                let sel = inst.clone();
                let exp_slot_sel = inputs.provider.clone();
                let c_exp = ctrl.clone();
                let exp_slot = inputs.provider.clone();
                let c_en = ctrl.clone();
                let iid_en = iid.clone();
                let c_up = ctrl.clone();
                let iid_up = iid.clone();
                let c_dn = ctrl.clone();
                let iid_dn = iid.clone();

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
                                        c_sel.select_service_instance(&sel.instance_id);
                                        exp_slot_sel.open(&c_sel, Some(ProviderDraft::saved(&c_sel.settings, &sel)), window, cx);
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
                                            if enabled && c_en.settings.current_service_id() == iid_en {
                                                c_en.repair_provider_selection();
                                            }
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
                                    .child(inputs.is_highlighted(&format!("inst-exp-{iid}")).control(action_pill_icon(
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
                                            let draft = (!expanded).then(|| ProviderDraft::saved(&c_exp.settings, &inst));
                                            exp_slot.open(&c_exp, draft, window, cx);
                                            cx.refresh_windows();
                                        },
                                    ).aria_expanded(expanded), None)),
                            ),
                    )
                    .when_some(open, |el, editor| el.child(render_editor(ctrl, palette, &inputs.provider, editor)))
            }))
            .when_some(editor.as_ref().filter(|e| e.draft.staged), |el, editor| {
                el.child(render_editor(ctrl, palette, &inputs.provider, editor))
            })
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
                                    let add_slot = inputs.provider_add_open.clone();
                                    let provider = inputs.provider.clone();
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
                                            let draft = ProviderDraft::stage(&c_add.settings, sid);
                                            provider.open(&c_add, Some(draft), window, cx);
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

/// Clock-evaluated display state for the Gestu Plans card in Settings -> Services.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ProCardViewState {
    is_paid_active: bool,
    is_expired: bool,
    is_unlock: bool,
    is_lite: bool,
    is_ultra: bool,
    paid_cloud: bool,
    has_stored_licence: bool,
}

impl ProCardViewState {
    fn resolve(
        pro_manager: &gestu_llm::pro::ProManager,
        total_privacy: bool,
        now_epoch_ms: i64,
    ) -> Self {
        let ent = pro_manager.entitlement_at(now_epoch_ms);
        let effective_plan = pro_manager.effective_plan(now_epoch_ms);
        let is_paid_active = effective_plan.is_paid();
        let is_unlock = ent.allowed && ent.plan == gestu_llm::pro::ProPlan::Unlock;
        let is_ultra = effective_plan == gestu_llm::pro::ProPlan::Ultra;
        let is_lite = !is_unlock && !is_ultra && effective_plan == gestu_llm::pro::ProPlan::Lite;
        let is_expired = !is_paid_active
            && (ent.status.eq_ignore_ascii_case("expired")
                || pro_manager.local_licence_state(now_epoch_ms).status
                    == gestu_llm::pro::LicenceStatus::Expired);
        let paid_cloud = ent.allowed
            && !is_unlock
            && !total_privacy
            && !pro_manager.virtual_key_at(now_epoch_ms).is_empty();
        let has_stored_licence = pro_manager.has_stored_licence_token();
        Self {
            is_paid_active,
            is_expired,
            is_unlock,
            is_lite,
            is_ultra,
            paid_cloud,
            has_stored_licence,
        }
    }

    fn badge_label(self) -> &'static str {
        if self.is_ultra {
            "Gestu Ultra"
        } else if self.is_unlock {
            "Pro Unlock"
        } else if self.is_lite {
            "Lite active"
        } else if self.is_paid_active {
            "Pro active"
        } else if self.is_expired {
            "Expired"
        } else {
            "Free"
        }
    }

    fn badge_tone(self) -> BadgeTone {
        if self.is_paid_active {
            BadgeTone::Ok
        } else if self.is_expired {
            BadgeTone::Warn
        } else {
            BadgeTone::Neutral
        }
    }
}

/// The managed route is separate from the editable provider list.
fn render_free_and_pro_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
) -> Div {
    use crate::pro_checkout::ProBilling;

    let quota = ctrl.pro_manager.quota();
    let now = Utc::now().timestamp_millis();
    let view =
        ProCardViewState::resolve(&ctrl.pro_manager, ctrl.settings.total_privacy_mode(), now);
    let is_pro_active = view.is_paid_active;
    let paid_cloud = view.paid_cloud;
    let line = hairline(palette);

    let c_claim = ctrl.clone();
    let c_refresh = ctrl.clone();
    let c_release = ctrl.clone();
    let k_input = inputs.pro_key.clone();

    let plan_tile = |billing: ProBilling,
                     title: &'static str,
                     note: &'static str,
                     cta: &'static str,
                     primary: bool| {
        let c_buy = ctrl.clone();
        div()
            .flex_1()
            .min_w(px(200.0))
            .p(px(14.0))
            .rounded(px(GestuRadius::CONTROL))
            .border_1()
            .border_color(if primary {
                argb_alpha(palette.primary, 0.6)
            } else {
                line
            })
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
                cta,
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
    let card = container
        .w_full()
        .min_w_0()
        .p(px(18.0))
        .when(hl.highlighted, |d| d.border_2().border_color(argb_to_hsla(palette.primary)))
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
                    view.badge_label(),
                    Some(if is_pro_active { IconName::CircleCheck } else { IconName::Key }),
                    view.badge_tone(),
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
                    let usage_text = if quota.limit_tokens <= 0 {
                        if view.is_ultra {
                            format!(
                                "Frontier models (ChatGPT 6.3 Astra & Gemini 4 Neon) with DeepSeek Max overflow, all Pro tools · 2 devices ({} tokens used)",
                                quota.used_tokens
                            )
                        } else {
                            format!("This month: {} tokens used", quota.used_tokens)
                        }
                    } else if view.is_ultra {
                        format!(
                            "Frontier models (ChatGPT 6.3 Astra & Gemini 4 Neon) with DeepSeek Max overflow, all Pro tools · 2 devices ({} of {} tokens)",
                            quota.used_tokens, quota.limit_tokens
                        )
                    } else {
                        format!(
                            "This month: {} of {} tokens used",
                            quota.used_tokens, quota.limit_tokens
                        )
                    };
                    row.child(
                        div()
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child(usage_text),
                    )
                }),
        )
        .child({
            let c = ctrl.clone();
            let private = ctrl.settings.total_privacy_mode();
            let available = !private && ctrl.free_cloud.is_available();
            let selected = available && ctrl.free_cloud.check_access().is_ok();
            let label = if private {
                "Total Privacy keeps remote services off.".to_owned()
            } else {
                "Always-free Gestu Cloud inference guided by the server. No in-app usage or time lock.".to_owned()
            };
            div().flex().flex_row().flex_wrap().items_center().gap(px(10.0))
                .when(available, |row| row.child(chip_pill("select-gestu-free",
                    if selected { "Using Gestu Cloud (Free)" } else { "Use Gestu Cloud (Free)" },
                    selected, palette, move |_, cx| {
                        c.select_free_cloud();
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
                        ProBilling::UltraMonthly,
                        "Gestu Ultra",
                        "Frontier models (ChatGPT 6.3 Astra & Gemini 4 Neon) with DeepSeek Max overflow, all Pro tools and 2 devices.",
                        "Subscribe monthly",
                        true,
                    ))
                    .child(plan_tile(
                        ProBilling::UltraYearly,
                        "Gestu Ultra (Yearly)",
                        "Frontier models (ChatGPT 6.3 Astra & Gemini 4 Neon) with DeepSeek Max overflow, all Pro tools and 2 devices. Billed yearly, save 2 months.",
                        "Subscribe yearly",
                        false,
                    ))
                    .child(plan_tile(
                        ProBilling::Monthly,
                        "Pro",
                        "Advanced tools, unlimited schedules and a monthly cloud allowance.",
                        "Subscribe monthly",
                        false,
                    ))
                    .child(plan_tile(
                        ProBilling::Unlock,
                        "Pro Unlock",
                        "Advanced tools and unlimited schedules. No recurring cloud allowance.",
                        "Get Pro Unlock",
                        false,
                    )),
            )
        })
        .when(is_pro_active && !view.is_ultra, |el| {
            el.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(10.0))
                    .child(plan_tile(
                        ProBilling::UltraMonthly,
                        "Upgrade to Gestu Ultra",
                        "Frontier models (ChatGPT 6.3 Astra & Gemini 4 Neon) with DeepSeek Max overflow, all Pro tools and 2 devices.",
                        "Subscribe monthly",
                        true,
                    ))
                    .child(plan_tile(
                        ProBilling::UltraYearly,
                        "Gestu Ultra (Yearly)",
                        "Frontier models (ChatGPT 6.3 Astra & Gemini 4 Neon) with DeepSeek Max overflow, all Pro tools and 2 devices. Billed yearly, save 2 months.",
                        "Subscribe yearly",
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
                } else if view.is_expired {
                    "Your previous plan expired. Refresh if you renewed, or subscribe again below:"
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
                            let now = Utc::now().timestamp_millis();
                            let msg = match c2.pro_manager.redeem(&code, now).await {
                                Ok(ok) => ok,
                                Err(e) => e,
                            };
                            let after = Utc::now().timestamp_millis();
                            c2.free_cloud.reconcile_route(
                                c2.pro_manager.effective_plan(after).is_paid(),
                                after,
                            );
                            let _ = c2.ui_tx.send(UiNotification::StatusMessage(msg));
                            let _ = c2.ui_tx.send(UiNotification::Refresh);
                        });
                    },
                ))
                .when(is_pro_active || view.has_stored_licence, |row| {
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
                                let after = Utc::now().timestamp_millis();
                                c2.free_cloud.reconcile_route(
                                    c2.pro_manager.effective_plan(after).is_paid(),
                                    after,
                                );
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
                                let after = Utc::now().timestamp_millis();
                                c2.free_cloud.reconcile_route(
                                    c2.pro_manager.effective_plan(after).is_paid(),
                                    after,
                                );
                                let _ = c2.ui_tx.send(UiNotification::StatusMessage(
                                    "Released this PC's Pro seat".into(),
                                ));
                                let _ = c2.ui_tx.send(UiNotification::Refresh);
                            });
                        },
                    ))
                }),
        );
    hl.wrap(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use gestu_llm::pro::{MILLIS_PER_DAY, ProEntitlement, ProKeyProvisioner, ProManager, ProPlan};
    use gestu_storage::settings::{
        AppSettings, KEY_PRO_ENTITLEMENT, KEY_PRO_LICENCE_KEY, KEY_PRO_LOCAL_LICENCE_ISSUED_AT,
        KEY_PRO_LOCAL_LICENCE_KEY, KEY_PRO_VIRTUAL_KEY,
    };
    use std::sync::Arc;

    #[test]
    fn services_editor_pins_add_provider_dropdown_and_no_think_chips() {
        let src = include_str!("sections_services.rs");
        assert!(src.contains("\"Add provider\""));
        let think_pat = ["Thi", "nk: {label}"].concat();
        assert!(!src.contains(&think_pat));
        let old_label = ["Add Provider (Local", " On-Device & Cloud):"].concat();
        assert!(!src.contains(&old_label));
    }

    #[test]
    fn pro_card_view_state_relocks_and_shows_expired_after_canceled_period_end() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let pro = ProManager::new(
            settings.clone(),
            ProKeyProvisioner::new(reqwest::Client::new()),
        );
        let now = 1_766_000_000_000i64;
        let period_end = now + MILLIS_PER_DAY;

        // Fresh Free state
        let free = ProCardViewState::resolve(&pro, false, now);
        assert!(!free.is_paid_active);
        assert!(!free.is_expired);
        assert!(!free.paid_cloud);
        assert!(!free.has_stored_licence);
        assert_eq!(free.badge_label(), "Free");

        // Canceled monthly Pro with stored licence token & virtual key
        let ent = ProEntitlement {
            allowed: true,
            plan: ProPlan::Pro,
            status: "canceled".to_string(),
            expires_at_epoch_ms: Some(period_end),
            grace_period_ends_at_epoch_ms: Some(period_end + 7 * MILLIS_PER_DAY),
            ..Default::default()
        };
        settings.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&ent).unwrap());
        settings.put_string(KEY_PRO_LICENCE_KEY, "GESTU2.seat.sig");
        settings.put_string(KEY_PRO_VIRTUAL_KEY, "msk_live");

        // Before period_end: active with paid cloud
        let active = ProCardViewState::resolve(&pro, false, period_end - 1);
        assert!(active.is_paid_active);
        assert!(!active.is_expired);
        assert!(active.paid_cloud);
        assert_eq!(active.badge_label(), "Pro active");

        // At and after period_end: relocked, shows Expired, hides paid cloud, keeps Refresh/Release available
        let expired = ProCardViewState::resolve(&pro, false, period_end);
        assert!(!expired.is_paid_active);
        assert!(expired.is_expired);
        assert!(!expired.paid_cloud);
        assert!(expired.has_stored_licence);
        assert_eq!(expired.badge_label(), "Expired");
        assert!(matches!(expired.badge_tone(), BadgeTone::Warn));

        // Expired local Sovereign DeepSeek key also shows Expired
        let local_settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        local_settings.put_string(KEY_PRO_LOCAL_LICENCE_KEY, "sk-1234567890abcdefghij");
        local_settings
            .raw()
            .put_long(KEY_PRO_LOCAL_LICENCE_ISSUED_AT, now - 400 * MILLIS_PER_DAY);
        let local_pro = ProManager::new(
            local_settings,
            ProKeyProvisioner::new(reqwest::Client::new()),
        );
        let local_expired = ProCardViewState::resolve(&local_pro, false, now);
        assert!(!local_expired.is_paid_active);
        assert!(local_expired.is_expired);
        assert_eq!(local_expired.badge_label(), "Expired");
    }

    #[test]
    fn pro_card_view_state_shows_gestu_ultra_active_and_relocks_after_expiry() {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let pro = ProManager::new(
            settings.clone(),
            ProKeyProvisioner::new(reqwest::Client::new()),
        );
        let now = 1_766_000_000_000i64;
        let period_end = now + 30 * MILLIS_PER_DAY;
        let ent = ProEntitlement {
            allowed: true,
            plan: ProPlan::Ultra,
            product_id: "gestu_ultra_monthly".to_string(),
            status: "canceled".to_string(),
            expires_at_epoch_ms: Some(period_end),
            grace_period_ends_at_epoch_ms: Some(period_end + 7 * MILLIS_PER_DAY),
            device_limit: 2,
            ..Default::default()
        };
        settings.put_string(KEY_PRO_ENTITLEMENT, &serde_json::to_string(&ent).unwrap());
        settings.put_string(KEY_PRO_LICENCE_KEY, "GESTU2.ultra.sig");
        settings.put_string(KEY_PRO_VIRTUAL_KEY, "msk_ultra_live");

        let active = ProCardViewState::resolve(&pro, false, period_end - 1);
        assert!(active.is_paid_active);
        assert!(active.is_ultra);
        assert!(!active.is_lite);
        assert!(!active.is_unlock);
        assert!(!active.is_expired);
        assert!(active.paid_cloud);
        assert_eq!(active.badge_label(), "Gestu Ultra");
        assert!(matches!(active.badge_tone(), BadgeTone::Ok));

        let expired = ProCardViewState::resolve(&pro, false, period_end);
        assert!(!expired.is_paid_active);
        assert!(!expired.is_ultra);
        assert!(expired.is_expired);
        assert!(!expired.paid_cloud);
        assert!(expired.has_stored_licence);
        assert_eq!(expired.badge_label(), "Expired");
        assert!(matches!(expired.badge_tone(), BadgeTone::Warn));
    }

    #[test]
    fn ultra_copy_references_frontier_models_and_omits_legacy_phrase() {
        let src = include_str!("sections_services.rs");
        assert!(src.contains(
            "Frontier models (ChatGPT 6.3 Astra & Gemini 4 Neon) with DeepSeek Max overflow"
        ));
        let legacy = ["GPT-6.3 Astra ", "flagship cloud"].concat();
        assert!(!src.contains(&legacy));
    }
}
