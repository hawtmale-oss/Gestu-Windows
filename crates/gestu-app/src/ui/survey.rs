//! Non-intrusive 7-day Free-tier 5-part feedback questionnaire dialog.

use std::sync::Arc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::icons::IconName;
use crate::market_survey::{
    MarketSurveyAnswers, SURVEY_AI_TOOL_OPTIONS, SURVEY_DEVICE_OPTIONS, SURVEY_HESITATION_OPTIONS,
    SURVEY_JOB_OPTIONS, SURVEY_SOURCE_OPTIONS,
};
use crate::pro_checkout::ProBilling;
use crate::theme::{GestuPalette, argb_to_hsla};
use crate::ui::settings::{action_pill, action_pill_icon, chip_pill};
use crate::ui::tokens::{
    CalloutTone, EmbossedVariant, GestuRadius, GestuSpacing, bar_hairline, callout_box, card_plate,
    embossed_button, hero_card_plate, keycap_badge, modal_backdrop, recessed_well,
    section_icon_tile,
};

pub const SURVEY_STEP_COUNT: usize = 5;
pub const SURVEY_REWARD_STEP: usize = 5;

/// Shell-owned modal state for the 5-part feedback questionnaire.
#[derive(Debug, Clone, Default)]
pub struct SurveyUiState {
    pub open: bool,
    pub step: usize,
    pub answers: MarketSurveyAnswers,
    pub submitting: bool,
    pub error: Option<String>,
    pub promo_code: Option<String>,
    pub copied: bool,
}

impl SurveyUiState {
    pub fn new(open: bool) -> Self {
        Self {
            open,
            ..Default::default()
        }
    }

    pub fn toggle_device(&mut self, value: &str) {
        toggle_vec_item(&mut self.answers.devices, value);
    }

    pub fn toggle_ai_tool(&mut self, value: &str) {
        toggle_vec_item(&mut self.answers.ai_tools, value);
    }

    pub fn set_primary_job(&mut self, value: &str) {
        toggle_single_item(&mut self.answers.primary_job, value);
    }

    pub fn set_hesitation(&mut self, value: &str) {
        toggle_single_item(&mut self.answers.hesitation, value);
    }

    pub fn set_source(&mut self, value: &str) {
        toggle_single_item(&mut self.answers.source, value);
    }
}

fn toggle_vec_item(list: &mut Vec<String>, value: &str) {
    if let Some(pos) = list.iter().position(|item| item == value) {
        list.remove(pos);
    } else {
        list.push(value.to_string());
    }
}

fn toggle_single_item(slot: &mut Option<String>, value: &str) {
    if slot.as_deref() == Some(value) {
        *slot = None;
    } else {
        *slot = Some(value.to_string());
    }
}

/// Text inputs owned by `GestuShell` for optional notes on each step and optional email.
#[derive(Clone)]
pub struct SurveyInputs {
    pub notes: [Entity<InputState>; SURVEY_STEP_COUNT],
    pub email: Entity<InputState>,
}

impl SurveyInputs {
    pub fn read_into(&self, answers: &mut MarketSurveyAnswers, app: &App) {
        answers.devices_note = self.notes[0].read(app).value().to_string();
        answers.ai_tools_note = self.notes[1].read(app).value().to_string();
        answers.primary_job_note = self.notes[2].read(app).value().to_string();
        answers.hesitation_note = self.notes[3].read(app).value().to_string();
        answers.missing_feature = self.notes[4].read(app).value().to_string();
        answers.email = self.email.read(app).value().to_string();
    }
}

/// Actions wired by `GestuShell`.
pub struct SurveyCallbacks {
    pub on_dismiss: Arc<dyn Fn(&mut App) + 'static>,
    pub on_toggle_device: Arc<dyn Fn(String, &mut App) + 'static>,
    pub on_toggle_ai_tool: Arc<dyn Fn(String, &mut App) + 'static>,
    pub on_select_job: Arc<dyn Fn(String, &mut App) + 'static>,
    pub on_select_hesitation: Arc<dyn Fn(String, &mut App) + 'static>,
    pub on_select_source: Arc<dyn Fn(String, &mut App) + 'static>,
    pub on_back: Arc<dyn Fn(&mut App) + 'static>,
    pub on_next: Arc<dyn Fn(&mut App) + 'static>,
    pub on_submit: Arc<dyn Fn(&mut App) + 'static>,
    pub on_copy_code: Arc<dyn Fn(String, &mut App) + 'static>,
    pub on_subscribe: Arc<dyn Fn(ProBilling, Option<String>, &mut App) + 'static>,
    pub on_open_plans: Arc<dyn Fn(&mut App) + 'static>,
}

fn step_meta(step: usize) -> (&'static str, &'static str, &'static str) {
    match step {
        0 => (
            "Which devices & OS do you use?",
            "Pick all that apply.",
            "Optional note (e.g. tablet, laptop, distro)...",
        ),
        1 => (
            "Which AI tools do you use & spend on monthly?",
            "Pick all that apply.",
            "Optional note on your setup...",
        ),
        2 => (
            "What is the #1 job you want Gestu to handle?",
            "Pick the one that matters most.",
            "Optional note...",
        ),
        3 => (
            "What is your biggest hesitation about upgrading?",
            "Honest answers help us prioritize what matters.",
            "Optional note...",
        ),
        _ => (
            "How did you find Gestu, and what's #1 missing?",
            "Thank you — finishing unlocks 10% off your first 3 monthly bills.",
            "#1 missing feature or wish (optional)...",
        ),
    }
}

pub fn render_survey_overlay(
    state: &SurveyUiState,
    palette: &GestuPalette,
    inputs: &SurveyInputs,
    callbacks: &SurveyCallbacks,
) -> Option<AnyElement> {
    if !state.open {
        return None;
    }

    let is_reward = state.step >= SURVEY_REWARD_STEP;
    let on_dismiss_bg = callbacks.on_dismiss.clone();
    let on_dismiss_btn = callbacks.on_dismiss.clone();

    let header_title = if is_reward {
        "Thanks for the feedback!"
    } else {
        "Quick feedback · 30 seconds"
    };
    let header_sub = if is_reward {
        "Your response helps shape Gestu."
    } else {
        "Get 10% off your first 3 months on Lite, Pro, or Ultra."
    };

    let progress = (!is_reward).then(|| {
        let mut row = div().w_full().flex().flex_row().gap(px(6.0));
        for i in 0..SURVEY_STEP_COUNT {
            let filled = i <= state.step;
            row = row.child(div().flex_1().h(px(4.0)).rounded(px(999.0)).bg(if filled {
                argb_to_hsla(palette.primary)
            } else {
                argb_to_hsla(palette.surface_container_high)
            }));
        }
        row
    });

    let body = if is_reward {
        render_reward_body(state, palette, callbacks)
    } else {
        render_step_body(state, palette, inputs, callbacks)
    };

    let footer = if is_reward {
        let on_done = callbacks.on_dismiss.clone();
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(bar_hairline(palette))
            .child(
                div()
                    .w_full()
                    .px(px(GestuSpacing::XL))
                    .py(px(GestuSpacing::MD))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("We'll never show this popup again."),
                    )
                    .child(action_pill(
                        "survey-done-btn",
                        "Done",
                        false,
                        false,
                        palette,
                        move |_, app| on_done(app),
                    )),
            )
    } else {
        let on_skip = callbacks.on_dismiss.clone();
        let on_back = callbacks.on_back.clone();
        let on_next = callbacks.on_next.clone();
        let on_submit = callbacks.on_submit.clone();
        let is_first = state.step == 0;
        let is_last = state.step + 1 == SURVEY_STEP_COUNT;
        let submitting = state.submitting;

        div()
            .w_full()
            .flex()
            .flex_col()
            .child(bar_hairline(palette))
            .child(
                div()
                    .w_full()
                    .px(px(GestuSpacing::XL))
                    .py(px(GestuSpacing::MD))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(GestuSpacing::SM))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(action_pill(
                                "survey-skip-btn",
                                "Not now",
                                false,
                                false,
                                palette,
                                move |_, app| on_skip(app),
                            ))
                            .when(!is_first, |el| {
                                el.child(action_pill_icon(
                                    "survey-back-btn",
                                    Some(IconName::ArrowLeft),
                                    "Back",
                                    false,
                                    false,
                                    palette,
                                    move |_, app| on_back(app),
                                ))
                            }),
                    )
                    .child(if is_last {
                        embossed_button(
                            "survey-submit-btn",
                            if submitting {
                                "Sending…"
                            } else {
                                "Submit & get 10% off"
                            },
                            Some(IconName::Sparkles),
                            EmbossedVariant::Primary,
                            palette,
                            submitting,
                        )
                        .on_click(move |_, _, app| {
                            if !submitting {
                                on_submit(app);
                            }
                        })
                        .into_any_element()
                    } else {
                        action_pill_icon(
                            "survey-next-btn",
                            Some(IconName::ArrowRight),
                            "Next",
                            true,
                            false,
                            palette,
                            move |_, app| on_next(app),
                        )
                        .into_any_element()
                    }),
            )
    };

    let card_shell = if is_reward {
        hero_card_plate(palette)
    } else {
        card_plate(palette)
    };

    Some(
        modal_backdrop(palette)
            .id("survey-backdrop")
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .on_click(move |_, _, app| on_dismiss_bg(app))
            .child(
                card_shell
                    .id("survey-card")
                    .w(px(580.0))
                    .max_w(px(580.0))
                    .max_h(px(560.0))
                    .rounded(px(GestuRadius::SHEET))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .on_click(|_, _, app| app.stop_propagation())
                    .child(
                        div()
                            .w_full()
                            .px(px(GestuSpacing::XL))
                            .py(px(GestuSpacing::MD))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_start()
                                    .justify_between()
                                    .gap(px(GestuSpacing::MD))
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(10.0))
                                            .child(section_icon_tile(
                                                if is_reward {
                                                    IconName::Sparkles
                                                } else {
                                                    IconName::MessageSquare
                                                },
                                                34.0,
                                                16.0,
                                                palette,
                                            ))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(16.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(argb_to_hsla(
                                                                palette.on_background,
                                                            ))
                                                            .child(header_title),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(12.0))
                                                            .text_color(argb_to_hsla(
                                                                palette.on_surface_variant,
                                                            ))
                                                            .child(header_sub),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(8.0))
                                            .when(!is_reward, |el| {
                                                el.child(keycap_badge(
                                                    format!(
                                                        "{} / {SURVEY_STEP_COUNT}",
                                                        state.step + 1
                                                    ),
                                                    palette,
                                                ))
                                            })
                                            .child(
                                                embossed_button(
                                                    "survey-close-btn",
                                                    "Close",
                                                    Some(IconName::X),
                                                    EmbossedVariant::Neutral,
                                                    palette,
                                                    false,
                                                )
                                                .h(px(28.0))
                                                .px(px(10.0))
                                                .text_size(px(12.0))
                                                .on_click(move |_, _, app| on_dismiss_btn(app)),
                                            ),
                                    ),
                            )
                            .when_some(progress, |el, bar| el.child(bar)),
                    )
                    .child(bar_hairline(palette))
                    .child(body)
                    .child(footer),
            )
            .into_any_element(),
    )
}

fn render_step_body(
    state: &SurveyUiState,
    palette: &GestuPalette,
    inputs: &SurveyInputs,
    callbacks: &SurveyCallbacks,
) -> AnyElement {
    let step = state.step.min(SURVEY_STEP_COUNT - 1);
    let (title, subtitle, _note_ph) = step_meta(step);

    let mut chips = div().w_full().flex().flex_row().flex_wrap().gap(px(8.0));
    match step {
        0 => {
            for (idx, opt) in SURVEY_DEVICE_OPTIONS.iter().enumerate() {
                let active = state.answers.devices.iter().any(|v| v == opt);
                let cb = callbacks.on_toggle_device.clone();
                let val = (*opt).to_string();
                chips = chips.child(chip_pill(
                    SharedString::from(format!("survey-dev-{idx}")),
                    *opt,
                    active,
                    palette,
                    move |_, app| cb(val.clone(), app),
                ));
            }
        }
        1 => {
            for (idx, opt) in SURVEY_AI_TOOL_OPTIONS.iter().enumerate() {
                let active = state.answers.ai_tools.iter().any(|v| v == opt);
                let cb = callbacks.on_toggle_ai_tool.clone();
                let val = (*opt).to_string();
                chips = chips.child(chip_pill(
                    SharedString::from(format!("survey-tool-{idx}")),
                    *opt,
                    active,
                    palette,
                    move |_, app| cb(val.clone(), app),
                ));
            }
        }
        2 => {
            for (idx, opt) in SURVEY_JOB_OPTIONS.iter().enumerate() {
                let active = state.answers.primary_job.as_deref() == Some(*opt);
                let cb = callbacks.on_select_job.clone();
                let val = (*opt).to_string();
                chips = chips.child(chip_pill(
                    SharedString::from(format!("survey-job-{idx}")),
                    *opt,
                    active,
                    palette,
                    move |_, app| cb(val.clone(), app),
                ));
            }
        }
        3 => {
            for (idx, opt) in SURVEY_HESITATION_OPTIONS.iter().enumerate() {
                let active = state.answers.hesitation.as_deref() == Some(*opt);
                let cb = callbacks.on_select_hesitation.clone();
                let val = (*opt).to_string();
                chips = chips.child(chip_pill(
                    SharedString::from(format!("survey-hes-{idx}")),
                    *opt,
                    active,
                    palette,
                    move |_, app| cb(val.clone(), app),
                ));
            }
        }
        _ => {
            for (idx, opt) in SURVEY_SOURCE_OPTIONS.iter().enumerate() {
                let active = state.answers.source.as_deref() == Some(*opt);
                let cb = callbacks.on_select_source.clone();
                let val = (*opt).to_string();
                chips = chips.child(chip_pill(
                    SharedString::from(format!("survey-src-{idx}")),
                    *opt,
                    active,
                    palette,
                    move |_, app| cb(val.clone(), app),
                ));
            }
        }
    }

    let note_input = &inputs.notes[step];
    let mut content = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(GestuSpacing::XL))
        .py(px(GestuSpacing::LG))
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(subtitle),
                ),
        )
        .child(chips)
        .child(
            recessed_well(palette)
                .w_full()
                .px(px(10.0))
                .py(px(5.0))
                .child(Input::new(note_input).appearance(false).bordered(false)),
        );

    if step + 1 == SURVEY_STEP_COUNT {
        content = content
            .child(
                recessed_well(palette)
                    .w_full()
                    .px(px(10.0))
                    .py(px(5.0))
                    .child(Input::new(&inputs.email).appearance(false).bordered(false)),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(
                        "Privacy: only the answers above are sent — never chats, files, or keys.",
                    ),
            );
    }

    if let Some(err) = state.error.as_deref() {
        content = content.child(callout_box(
            CalloutTone::Error,
            None,
            None,
            err.to_string(),
            palette,
        ));
    }

    content.into_any_element()
}

fn render_reward_body(
    state: &SurveyUiState,
    palette: &GestuPalette,
    callbacks: &SurveyCallbacks,
) -> AnyElement {
    let mut content = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(GestuSpacing::XL))
        .py(px(GestuSpacing::LG))
        .flex()
        .flex_col()
        .gap(px(14.0));

    if let Some(code) = state.promo_code.clone() {
        let on_copy = callbacks.on_copy_code.clone();
        let copy_code = code.clone();
        let copied = state.copied;

        let sub_tile = |billing: ProBilling, title: &'static str, primary: bool| {
            let on_sub = callbacks.on_subscribe.clone();
            let code_for_sub = Some(code.clone());
            let tile = if primary {
                hero_card_plate(palette)
            } else {
                card_plate(palette)
            };
            tile.flex_1()
                .min_w(px(155.0))
                .p(px(12.0))
                .rounded(px(GestuRadius::CHIP))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(billing.price_label()),
                )
                .child(
                    embossed_button(
                        SharedString::from(format!("survey-sub-{}", billing.plan_param())),
                        "Apply 10% off & Subscribe",
                        None,
                        if primary {
                            EmbossedVariant::Primary
                        } else {
                            EmbossedVariant::Neutral
                        },
                        palette,
                        false,
                    )
                    .w_full()
                    .text_size(px(11.5))
                    .px(px(10.0))
                    .on_click(move |_, _, app| on_sub(billing, code_for_sub.clone(), app)),
                )
        };

        content = content
            .child(
                hero_card_plate(palette)
                    .w_full()
                    .p(px(14.0))
                    .rounded(px(GestuRadius::CHIP))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .child("Your single-use code (10% off first 3 months)"),
                            )
                            .child(
                                div()
                                    .font_family("JetBrains Mono")
                                    .text_size(px(18.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(argb_to_hsla(palette.primary))
                                    .child(code.clone()),
                            ),
                    )
                    .child(
                        embossed_button(
                            "survey-copy-code-btn",
                            if copied { "Copied!" } else { "Copy code" },
                            Some(if copied {
                                IconName::CopyCheck
                            } else {
                                IconName::Copy
                            }),
                            if copied {
                                EmbossedVariant::Tonal
                            } else {
                                EmbossedVariant::Neutral
                            },
                            palette,
                            false,
                        )
                        .on_click(move |_, _, app| on_copy(copy_code.clone(), app)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(10.0))
                    .child(sub_tile(ProBilling::LiteMonthly, "Gestu Lite", false))
                    .child(sub_tile(ProBilling::Monthly, "Gestu Pro", false))
                    .child(sub_tile(ProBilling::UltraMonthly, "Gestu Ultra", true)),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(
                        "Applies automatically at Stripe checkout for monthly Lite, Pro, or Ultra.",
                    ),
            );
    } else {
        let on_plans = callbacks.on_open_plans.clone();
        content = content
            .child(
                div()
                    .text_size(px(14.0))
                    .text_color(argb_to_hsla(palette.on_background))
                    .child("Your feedback has been saved. Thanks for helping make Gestu better!"),
            )
            .child(action_pill_icon(
                "survey-open-plans-btn",
                Some(IconName::Sparkles),
                "View Gestu plans",
                true,
                false,
                palette,
                move |_, app| on_plans(app),
            ));
    }

    content.into_any_element()
}

/// Placeholder helper for `GestuShell` input initialization.
pub fn survey_note_placeholder(step: usize) -> &'static str {
    step_meta(step.min(SURVEY_STEP_COUNT - 1)).2
}

pub const SURVEY_EMAIL_PLACEHOLDER: &str = "Optional email (if you'd like a copy of your code)";
