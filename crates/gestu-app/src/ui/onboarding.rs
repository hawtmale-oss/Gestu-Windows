use std::sync::Arc;

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};

use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnboardingStep {
    #[default]
    Welcome,
    Privacy,
    Voice,
    ModelSetup,
    Ready,
}

impl OnboardingStep {
    pub const ALL: &'static [Self] = &[
        Self::Welcome,
        Self::Privacy,
        Self::Voice,
        Self::ModelSetup,
        Self::Ready,
    ];

    pub fn index(self) -> usize {
        match self {
            Self::Welcome => 0,
            Self::Privacy => 1,
            Self::Voice => 2,
            Self::ModelSetup => 3,
            Self::Ready => 4,
        }
    }

    pub fn total() -> usize {
        Self::ALL.len()
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome",
            Self::Privacy => "Privacy",
            Self::Voice => "Voice",
            Self::ModelSetup => "Models",
            Self::Ready => "Ready",
        }
    }

    pub fn next(self) -> Option<Self> {
        match self {
            Self::Welcome => Some(Self::Privacy),
            Self::Privacy => Some(Self::Voice),
            Self::Voice => Some(Self::ModelSetup),
            Self::ModelSetup => Some(Self::Ready),
            Self::Ready => None,
        }
    }

    pub fn prev(self) -> Option<Self> {
        match self {
            Self::Welcome => None,
            Self::Privacy => Some(Self::Welcome),
            Self::Voice => Some(Self::Privacy),
            Self::ModelSetup => Some(Self::Voice),
            Self::Ready => Some(Self::ModelSetup),
        }
    }
}

/// User choices collected across the 5-step FirstNight onboarding wizard.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OnboardingDraft {
    pub total_privacy: bool,
    pub read_replies_aloud: bool,
    pub prefer_local: bool,
    pub api_key_provider: Option<String>,
}

impl OnboardingDraft {
    /// Returns a copy with `total_privacy` updated; enabling Total Privacy automatically forces
    /// `prefer_local = true` and clears any remote cloud provider selection.
    pub fn with_total_privacy(&self, enabled: bool) -> Self {
        let mut next = self.clone();
        next.total_privacy = enabled;
        if enabled {
            next.prefer_local = true;
            next.api_key_provider = None;
        }
        next
    }

    pub fn with_read_replies_aloud(&self, enabled: bool) -> Self {
        let mut next = self.clone();
        next.read_replies_aloud = enabled;
        next
    }

    pub fn with_prefer_local(&self, prefer_local: bool) -> Self {
        let mut next = self.clone();
        next.prefer_local = prefer_local;
        if prefer_local {
            next.api_key_provider = None;
        } else {
            next.total_privacy = false;
        }
        next
    }

    pub fn with_api_key_provider(&self, provider_id: Option<String>) -> Self {
        let mut next = self.clone();
        next.api_key_provider = provider_id;
        if next.api_key_provider.is_some() {
            next.prefer_local = false;
            next.total_privacy = false;
        }
        next
    }
}

pub type OnboardingStepCallback = Arc<dyn Fn(OnboardingStep, &mut App) + Send + Sync>;
pub type OnboardingDraftCallback = Arc<dyn Fn(OnboardingDraft, &mut App) + Send + Sync>;
pub type OnboardingSkipCallback = Arc<dyn Fn(&mut App) + Send + Sync>;

/// Callbacks wired by `shell.rs` to advance steps, update the draft, skip, or finish onboarding.
#[derive(Clone)]
pub struct OnboardingCallbacks {
    pub on_step_change: OnboardingStepCallback,
    pub on_draft_change: OnboardingDraftCallback,
    pub on_skip: OnboardingSkipCallback,
    pub on_complete: OnboardingDraftCallback,
}

const STARTER_PROVIDERS: &[(&str, &str)] = &[
    ("gestu-free", "Gestu Free Cloud"),
    ("openai", "OpenAI"),
    ("anthropic", "Anthropic"),
    ("gemini", "Gemini"),
    ("deepseek", "DeepSeek"),
    ("openrouter", "OpenRouter"),
];

/// Renders the full-viewport `FirstNight` onboarding overlay matching `FirstNightHost.kt`.
pub fn render_onboarding(
    step: OnboardingStep,
    draft: &OnboardingDraft,
    palette: &GestuPalette,
    callbacks: &OnboardingCallbacks,
) -> impl IntoElement {
    let line = hairline(palette);
    let step_idx = step.index();
    let total_steps = OnboardingStep::total();
    let on_skip_top = callbacks.on_skip.clone();
    let on_skip_footer = callbacks.on_skip.clone();
    let on_step_back = callbacks.on_step_change.clone();
    let on_step_next = callbacks.on_step_change.clone();
    let on_complete = callbacks.on_complete.clone();
    let draft_for_complete = draft.clone();

    div()
        .size_full()
        .bg(argb_to_hsla(palette.background))
        .text_color(argb_to_hsla(palette.on_background))
        .overflow_y_scrollbar()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .p(px(28.0))
        .child(
            div()
                .w_full()
                .max_w(px(620.0))
                .rounded(px(20.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container_low))
                .p(px(28.0))
                .flex()
                .flex_col()
                .gap(px(22.0))
                // --- Progress Header + Top Skip ---
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .children(OnboardingStep::ALL.iter().copied().map(|s| {
                                    let active = s == step;
                                    let completed = s.index() < step_idx;
                                    div()
                                        .px(px(8.0))
                                        .py(px(3.0))
                                        .rounded(px(999.0))
                                        .bg(if active {
                                            argb_to_hsla(palette.primary_container)
                                        } else if completed {
                                            argb_alpha(palette.primary, 0.22)
                                        } else {
                                            argb_to_hsla(palette.surface_container)
                                        })
                                        .text_size(px(11.0))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if active {
                                            argb_to_hsla(palette.on_primary_container)
                                        } else {
                                            argb_to_hsla(palette.on_surface_variant)
                                        })
                                        .child(s.label())
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(format!("{} / {total_steps}", step_idx + 1)),
                                )
                                .child(
                                    div()
                                        .id("onboarding-skip-top")
                                        .cursor_pointer()
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container)))
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .on_click(move |_, _, cx| {
                                            on_skip_top(cx);
                                            cx.refresh_windows();
                                        })
                                        .child("Skip"),
                                ),
                        ),
                )
                // --- Step Body ---
                .child(match step {
                    OnboardingStep::Welcome => render_welcome_step(palette, line),
                    OnboardingStep::Privacy => {
                        render_privacy_step(draft, palette, line, &callbacks.on_draft_change)
                    }
                    OnboardingStep::Voice => {
                        render_voice_step(draft, palette, line, &callbacks.on_draft_change)
                    }
                    OnboardingStep::ModelSetup => {
                        render_model_step(draft, palette, line, &callbacks.on_draft_change)
                    }
                    OnboardingStep::Ready => render_ready_step(draft, palette, line),
                })
                // --- Footer Navigation ---
                .child(
                    div()
                        .w_full()
                        .pt(px(14.0))
                        .border_t_1()
                        .border_color(line)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .when_some(step.prev(), |el, prev_step| {
                                    let cb_back = on_step_back.clone();
                                    el.child(
                                        div()
                                            .id("onboarding-back")
                                            .cursor_pointer()
                                            .px(px(14.0))
                                            .py(px(8.0))
                                            .rounded(px(10.0))
                                            .border_1()
                                            .border_color(line)
                                            .bg(argb_to_hsla(palette.surface_container))
                                            .hover(|s| {
                                                s.bg(argb_to_hsla(palette.surface_container_high))
                                            })
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .on_click(move |_, _, cx| {
                                                cb_back(prev_step, cx);
                                                cx.refresh_windows();
                                            })
                                            .child("Back"),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .when(step != OnboardingStep::Ready, |el| {
                                    let skip_cb = on_skip_footer.clone();
                                    el.child(
                                        div()
                                            .id("onboarding-skip-footer")
                                            .cursor_pointer()
                                            .px(px(12.0))
                                            .py(px(8.0))
                                            .rounded(px(10.0))
                                            .hover(|s| {
                                                s.bg(argb_to_hsla(palette.surface_container))
                                            })
                                            .text_size(px(13.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .on_click(move |_, _, cx| {
                                                skip_cb(cx);
                                                cx.refresh_windows();
                                            })
                                            .child("Skip setup"),
                                    )
                                })
                                .child(if let Some(next_step) = step.next() {
                                    div()
                                        .id("onboarding-next")
                                        .cursor_pointer()
                                        .px(px(18.0))
                                        .py(px(8.0))
                                        .rounded(px(10.0))
                                        .bg(argb_to_hsla(palette.primary))
                                        .hover(|s| s.bg(argb_alpha(palette.primary, 0.88)))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_primary))
                                        .on_click(move |_, _, cx| {
                                            on_step_next(next_step, cx);
                                            cx.refresh_windows();
                                        })
                                        .child("Next")
                                        .into_any_element()
                                } else {
                                    div()
                                        .id("onboarding-get-started")
                                        .cursor_pointer()
                                        .px(px(20.0))
                                        .py(px(9.0))
                                        .rounded(px(10.0))
                                        .bg(argb_to_hsla(palette.primary))
                                        .hover(|s| s.bg(argb_alpha(palette.primary, 0.88)))
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_primary))
                                        .on_click(move |_, _, cx| {
                                            on_complete(draft_for_complete.clone(), cx);
                                            cx.refresh_windows();
                                        })
                                        .child("Get Started")
                                        .into_any_element()
                                }),
                        ),
                ),
        )
}

fn render_welcome_step(palette: &GestuPalette, line: gpui_kit::Hsla) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .font_family("Cinzel")
                        .text_size(px(26.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(argb_to_hsla(palette.primary))
                        .child("GESTU"),
                )
                .child(
                    div()
                        .text_size(px(20.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child("Your personal AI workspace on Windows"),
                )
                .child(
                    div()
                        .text_size(px(13.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Take a quick minute to choose your privacy posture, voice preferences, and local or cloud models. You can change everything later in Settings."),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(pillar_card(
                    "Local-First & Encrypted",
                    "Chats, memories, and API keys stay encrypted on this PC with Windows DPAPI and SQLCipher.",
                    palette,
                    line,
                ))
                .child(pillar_card(
                    "Native Windows Tools & Harness",
                    "Scoped file access, persistent PowerShell, MCP servers, scheduled tasks, and the 3-pane Gestu Harness IDE.",
                    palette,
                    line,
                ))
                .child(pillar_card(
                    "Local GGUF, Free Cloud, or BYOK",
                    "Run offline GGUF models with llama-server, use Gestu Free Cloud, or plug in any of 31 AI providers.",
                    palette,
                    line,
                )),
        )
        .into_any_element()
}

fn render_privacy_step(
    draft: &OnboardingDraft,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    on_draft: &OnboardingDraftCallback,
) -> AnyElement {
    let cb_local = on_draft.clone();
    let cb_hybrid = on_draft.clone();
    let d_local = draft.with_total_privacy(true);
    let d_hybrid = draft.with_total_privacy(false);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(step_header(
            "Choose your privacy boundary",
            "Total Privacy Mode hard-blocks every outbound cloud request, web search/fetch, and remote MCP server.",
            palette,
        ))
        .child(choice_card(
            "onboarding-privacy-hybrid",
            "Hybrid Local + Cloud (Recommended)",
            "Use local tools and models alongside cloud providers or Gestu Free Cloud whenever you choose.",
            !draft.total_privacy,
            palette,
            line,
            move |cx| cb_hybrid(d_hybrid.clone(), cx),
        ))
        .child(choice_card(
            "onboarding-privacy-total",
            "Total Privacy Mode (100% Offline)",
            "Zero outbound network traffic. Restricts inference strictly to local GGUF / loopback servers and stdio tools.",
            draft.total_privacy,
            palette,
            line,
            move |cx| cb_local(d_local.clone(), cx),
        ))
        .into_any_element()
}

fn render_voice_step(
    draft: &OnboardingDraft,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    on_draft: &OnboardingDraftCallback,
) -> AnyElement {
    let cb_on = on_draft.clone();
    let cb_off = on_draft.clone();
    let d_on = draft.with_read_replies_aloud(true);
    let d_off = draft.with_read_replies_aloud(false);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(step_header(
            "Voice & Dictation on Windows",
            "Gestu uses native Windows speech synthesis and dictation right on your PC — no audio leaves your device.",
            palette,
        ))
        .child(choice_card(
            "onboarding-voice-off",
            "Quiet Text Mode (Default)",
            "Read replies silently in chat. You can still click the microphone button to dictate prompts anytime.",
            !draft.read_replies_aloud,
            palette,
            line,
            move |cx| cb_off(d_off.clone(), cx),
        ))
        .child(choice_card(
            "onboarding-voice-on",
            "Read Replies Aloud",
            "Automatically speak completed assistant answers using your selected Windows TTS voice and speed.",
            draft.read_replies_aloud,
            palette,
            line,
            move |cx| cb_on(d_on.clone(), cx),
        ))
        .into_any_element()
}

fn render_model_step(
    draft: &OnboardingDraft,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    on_draft: &OnboardingDraftCallback,
) -> AnyElement {
    let cb_local = on_draft.clone();
    let cb_cloud = on_draft.clone();
    let d_local = draft.with_prefer_local(true);
    let d_cloud = draft.with_prefer_local(false);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(step_header(
            "Pick how you want to run models",
            "Run local GGUF models with llama-server on your GPU/CPU, or connect a cloud provider.",
            palette,
        ))
        .child(choice_card(
            "onboarding-model-local",
            "Local GGUF Engine (llama-server)",
            "Import .gguf models into Gestu Data\\models with GPU offload, Flash Attention, and KV-cache quantization.",
            draft.prefer_local,
            palette,
            line,
            move |cx| cb_local(d_local.clone(), cx),
        ))
        .child(choice_card(
            "onboarding-model-cloud",
            "Cloud AI / Bring Your Own Key",
            "Start with Gestu Free Cloud or add your own API key for OpenAI, Anthropic, Gemini, DeepSeek, and more.",
            !draft.prefer_local,
            palette,
            line,
            move |cx| cb_cloud(d_cloud.clone(), cx),
        ))
        .when(!draft.prefer_local && !draft.total_privacy, |el| {
            el.child(
                div()
                    .w_full()
                    .pt(px(6.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("Optional starter provider:"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(8.0))
                            .children(STARTER_PROVIDERS.iter().map(|(id, label)| {
                                let selected = draft.api_key_provider.as_deref() == Some(*id);
                                let next_draft = if selected {
                                    draft.with_api_key_provider(None)
                                } else {
                                    draft.with_api_key_provider(Some((*id).to_string()))
                                };
                                let cb = on_draft.clone();
                                div()
                                    .id(SharedString::from(format!("onboarding-prov-{id}")))
                                    .cursor_pointer()
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(999.0))
                                    .border_1()
                                    .border_color(if selected {
                                        argb_to_hsla(palette.primary)
                                    } else {
                                        line
                                    })
                                    .bg(if selected {
                                        argb_to_hsla(palette.primary_container)
                                    } else {
                                        argb_to_hsla(palette.surface_container)
                                    })
                                    .text_size(px(12.0))
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if selected {
                                        argb_to_hsla(palette.on_primary_container)
                                    } else {
                                        argb_to_hsla(palette.on_background)
                                    })
                                    .on_click(move |_, _, cx| {
                                        cb(next_draft.clone(), cx);
                                        cx.refresh_windows();
                                    })
                                    .child(*label)
                            })),
                    ),
            )
        })
        .into_any_element()
}

fn render_ready_step(
    draft: &OnboardingDraft,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
) -> AnyElement {
    let privacy_summary = if draft.total_privacy {
        "Total Privacy Mode (Offline Only)"
    } else {
        "Hybrid Local + Cloud"
    };
    let voice_summary = if draft.read_replies_aloud {
        "Read Replies Aloud Enabled"
    } else {
        "Quiet Text Mode"
    };
    let model_summary = if draft.prefer_local {
        "Local GGUF Engine (llama-server)".to_string()
    } else if let Some(prov) = &draft.api_key_provider {
        format!("Cloud / BYOK ({prov})")
    } else {
        "Cloud AI / BYOK".to_string()
    };

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(step_header(
            "You're all set",
            "Here is your starting setup. Everything stays editable anytime under Settings.",
            palette,
        ))
        .child(
            div()
                .w_full()
                .p(px(16.0))
                .rounded(px(12.0))
                .border_1()
                .border_color(line)
                .bg(argb_to_hsla(palette.surface_container))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(summary_row("Privacy", privacy_summary, palette))
                .child(summary_row("Voice", voice_summary, palette))
                .child(summary_row("Models", &model_summary, palette)),
        )
        .into_any_element()
}

fn step_header(title: &str, subtitle: &str, palette: &GestuPalette) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(20.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(13.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(subtitle.to_string()),
        )
}

fn pillar_card(
    title: &str,
    body: &str,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
) -> impl IntoElement {
    div()
        .w_full()
        .p(px(14.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(line)
        .bg(argb_to_hsla(palette.surface_container))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(title.to_string()),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(body.to_string()),
        )
}

fn choice_card(
    id: &'static str,
    title: &str,
    description: &str,
    selected: bool,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    on_select: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .p(px(15.0))
        .rounded(px(12.0))
        .border_1()
        .border_color(if selected {
            argb_to_hsla(palette.primary)
        } else {
            line
        })
        .bg(if selected {
            argb_alpha(palette.primary_container, 0.55)
        } else {
            argb_to_hsla(palette.surface_container)
        })
        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
        .flex()
        .flex_row()
        .items_start()
        .justify_between()
        .gap(px(12.0))
        .on_click(move |_, _, cx| {
            on_select(cx);
            cx.refresh_windows();
        })
        .child(
            div()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(description.to_string()),
                ),
        )
        .child(
            div()
                .w(px(20.0))
                .h(px(20.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(if selected {
                    argb_to_hsla(palette.primary)
                } else {
                    argb_to_hsla(palette.outline)
                })
                .bg(if selected {
                    argb_to_hsla(palette.primary)
                } else {
                    argb_alpha(palette.background, 0.0)
                })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.0))
                .font_weight(FontWeight::BOLD)
                .text_color(argb_to_hsla(palette.on_primary))
                .child(if selected { "✓" } else { "" }),
        )
}

fn summary_row(label: &str, value: &str, palette: &GestuPalette) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(12.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(value.to_string()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_steps_advance_and_retreat_cleanly() {
        assert_eq!(OnboardingStep::total(), 5);
        assert_eq!(OnboardingStep::Welcome.prev(), None);
        assert_eq!(OnboardingStep::Welcome.next(), Some(OnboardingStep::Privacy));
        assert_eq!(OnboardingStep::Privacy.next(), Some(OnboardingStep::Voice));
        assert_eq!(OnboardingStep::Voice.next(), Some(OnboardingStep::ModelSetup));
        assert_eq!(OnboardingStep::ModelSetup.next(), Some(OnboardingStep::Ready));
        assert_eq!(OnboardingStep::Ready.next(), None);
        assert_eq!(OnboardingStep::Ready.prev(), Some(OnboardingStep::ModelSetup));
    }

    #[test]
    fn onboarding_draft_enforces_privacy_and_provider_invariants() {
        let base = OnboardingDraft::default();
        assert!(!base.total_privacy);
        assert!(!base.read_replies_aloud);
        assert!(!base.prefer_local);
        assert_eq!(base.api_key_provider, None);

        // Selecting a cloud provider clears prefer_local and total_privacy.
        let cloud = base.with_api_key_provider(Some("anthropic".into()));
        assert_eq!(cloud.api_key_provider.as_deref(), Some("anthropic"));
        assert!(!cloud.prefer_local);
        assert!(!cloud.total_privacy);

        // Enabling Total Privacy forces prefer_local=true and clears cloud provider.
        let private = cloud.with_total_privacy(true);
        assert!(private.total_privacy);
        assert!(private.prefer_local);
        assert_eq!(private.api_key_provider, None);

        // Voice toggle is independent.
        let voice = private.with_read_replies_aloud(true);
        assert!(voice.read_replies_aloud);
        assert!(voice.total_privacy);
    }
}
