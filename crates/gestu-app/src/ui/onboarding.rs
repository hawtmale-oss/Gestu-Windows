use crate::turn_runtime::lock_recover;
use std::sync::{Arc, Mutex};

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, FontWeight, ImageSource, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledImage as _, div, img,
    prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{
    GestuRadius, GestuSemantics, GestuSpacing, accent_rule, card_plate, pro_glow_card_plate,
    row_icon_tile,
};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum WorkspaceDepth {
    #[default]
    Everyday,
    Workbench,
}

impl WorkspaceDepth {
    fn label(self) -> &'static str {
        match self {
            Self::Everyday => "Everyday Assistant",
            Self::Workbench => "Power Workbench",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ModelRunMode {
    Local,
    #[default]
    Hybrid,
    Cloud,
}

#[derive(Debug, Clone, Copy, Default)]
struct OnboardingUiExtras {
    depth: WorkspaceDepth,
    mode: ModelRunMode,
}

static ONBOARDING_EXTRAS: Mutex<OnboardingUiExtras> = Mutex::new(OnboardingUiExtras {
    depth: WorkspaceDepth::Everyday,
    mode: ModelRunMode::Local,
});

fn current_extras(draft: &OnboardingDraft) -> OnboardingUiExtras {
    let mut ex = *lock_recover(&ONBOARDING_EXTRAS);
    if draft.total_privacy || draft.prefer_local {
        ex.mode = ModelRunMode::Local;
    }
    ex
}

fn set_depth(depth: WorkspaceDepth) {
    lock_recover(&ONBOARDING_EXTRAS).depth = depth;
}

fn set_mode(mode: ModelRunMode) {
    lock_recover(&ONBOARDING_EXTRAS).mode = mode;
}

/// User choices collected across the 5-step FirstNight onboarding wizard.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OnboardingDraft {
    pub total_privacy: bool,
    pub read_replies_aloud: bool,
    /// S50: opt-in daily update check, chosen during setup (default off).
    pub auto_update_check: bool,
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

    pub fn with_auto_update_check(&self, enabled: bool) -> Self {
        let mut next = self.clone();
        next.auto_update_check = enabled;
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
    ("gestu-pro", "Gestu Pro"),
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
    let extras = current_extras(draft);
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
                .max_w(px(680.0))
                .rounded(px(GestuRadius::SHEET))
                .border_1()
                .border_color(argb_to_hsla(palette.outline_variant))
                .bg(argb_to_hsla(palette.surface_container_low))
                .shadow_lg()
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
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .rounded(px(GestuRadius::PILL))
                                        .border_1()
                                        .border_color(if active {
                                            argb_alpha(palette.secondary, 0.55)
                                        } else if completed {
                                            argb_alpha(palette.primary, 0.30)
                                        } else {
                                            argb_alpha(palette.outline_variant, 0.60)
                                        })
                                        .bg(if active {
                                            argb_to_hsla(palette.secondary_container)
                                        } else if completed {
                                            argb_alpha(palette.primary, 0.14)
                                        } else {
                                            argb_to_hsla(palette.surface_container)
                                        })
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .text_size(px(11.0))
                                        .font_weight(if active {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(if active {
                                            argb_to_hsla(palette.on_secondary_container)
                                        } else if completed {
                                            argb_to_hsla(palette.primary)
                                        } else {
                                            argb_to_hsla(palette.on_surface_variant)
                                        })
                                        .when(completed, |pill| {
                                            pill.child(icon(
                                                IconName::Check,
                                                px(11.0),
                                                argb_to_hsla(palette.primary),
                                            ))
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
                                        .font_family("JetBrains Mono")
                                        .text_size(px(11.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(format!("{} / {total_steps}", step_idx + 1)),
                                )
                                .child(
                                    div()
                                        .id("onboarding-skip-top")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(GestuRadius::SMALL))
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
                    OnboardingStep::Welcome => render_welcome_step(extras, palette),
                    OnboardingStep::Privacy => {
                        render_privacy_step(draft, palette, &callbacks.on_draft_change)
                    }
                    OnboardingStep::Voice => {
                        render_voice_step(draft, palette, &callbacks.on_draft_change)
                    }
                    OnboardingStep::ModelSetup => {
                        render_model_step(draft, extras, palette, line, &callbacks.on_draft_change)
                    }
                    OnboardingStep::Ready => render_ready_step(draft, extras, palette),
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
                                            .rounded(px(GestuRadius::CONTROL))
                                            .border_1()
                                            .border_color(line)
                                            .bg(argb_to_hsla(palette.surface_container))
                                            .hover(|s| {
                                                s.bg(argb_to_hsla(palette.surface_container_high))
                                            })
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .gap(px(6.0))
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .on_click(move |_, _, cx| {
                                                cb_back(prev_step, cx);
                                                cx.refresh_windows();
                                            })
                                            .child(icon(
                                                IconName::ArrowLeft,
                                                px(14.0),
                                                argb_to_hsla(palette.on_surface_variant),
                                            ))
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
                                            .rounded(px(GestuRadius::CONTROL))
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
                                        .py(px(9.0))
                                        .rounded(px(GestuRadius::PILL))
                                        .bg(argb_to_hsla(palette.primary))
                                        .hover(|s| s.opacity(0.90))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_primary))
                                        .on_click(move |_, _, cx| {
                                            on_step_next(next_step, cx);
                                            cx.refresh_windows();
                                        })
                                        .child("Continue")
                                        .child(icon(
                                            IconName::ArrowRight,
                                            px(14.0),
                                            argb_to_hsla(palette.on_primary),
                                        ))
                                        .into_any_element()
                                } else {
                                    div()
                                        .id("onboarding-get-started")
                                        .cursor_pointer()
                                        .px(px(22.0))
                                        .py(px(9.0))
                                        .rounded(px(GestuRadius::PILL))
                                        .bg(argb_to_hsla(palette.primary))
                                        .hover(|s| s.opacity(0.90))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_primary))
                                        .on_click(move |_, _, cx| {
                                            on_complete(draft_for_complete.clone(), cx);
                                            cx.refresh_windows();
                                        })
                                        .child(icon(
                                            IconName::Sparkles,
                                            px(14.5),
                                            argb_to_hsla(palette.on_primary),
                                        ))
                                        .child("Get Started")
                                        .into_any_element()
                                }),
                        ),
                ),
        )
}

fn render_welcome_step(extras: OnboardingUiExtras, palette: &GestuPalette) -> AnyElement {
    let emblem = crate::ui::horizon::emblem_png(palette);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(18.0))
        // Brand hero: Horizon sun mark + Cinzel wordmark + 72x2px gold accent rule
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.0))
                .child(
                    img(ImageSource::Image(emblem))
                        .w(px(64.0))
                        .h(px(64.0))
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    div()
                        .font_family("Cinzel")
                        .text_size(px(28.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(argb_to_hsla(palette.primary))
                        .child("GESTU"),
                )
                .child(accent_rule(palette, 72.0))
                .child(
                    div()
                        .pt(px(2.0))
                        .text_size(px(18.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child("Your personal AI workspace on Windows"),
                )
                .child(
                    div()
                        .max_w(px(520.0))
                        .text_center()
                        .text_size(px(13.0))
                        .line_height(px(19.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Choose your workspace depth, privacy posture, voice preferences, and local or cloud models. Everything stays editable anytime in Settings."),
                ),
        )
        // Everyday vs Workbench depth choice cards
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("HOW WILL YOU USE GESTU?"),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .gap(px(10.0))
                        .child(depth_card(
                            "onboarding-depth-everyday",
                            IconName::Compass,
                            "Everyday",
                            "Calm Horizon chat, Today focus panel, Interactive Studio, and hands-free voice.",
                            extras.depth == WorkspaceDepth::Everyday,
                            palette,
                            move |cx| {
                                set_depth(WorkspaceDepth::Everyday);
                                cx.refresh_windows();
                            },
                        ))
                        .child(depth_card(
                            "onboarding-depth-workbench",
                            IconName::Terminal,
                            "Workbench",
                            "Full 3-pane Harness IDE, persistent PowerShell, MCP servers, and local GGUF tuning.",
                            extras.depth == WorkspaceDepth::Workbench,
                            palette,
                            move |cx| {
                                set_depth(WorkspaceDepth::Workbench);
                                cx.refresh_windows();
                            },
                        )),
                ),
        )
        // Three core pillars
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(pillar_card(
                    IconName::ShieldCheck,
                    "Local-First & Encrypted",
                    "Chats, memories, and API keys stay encrypted on this PC with Windows DPAPI and SQLCipher.",
                    palette,
                ))
                .child(pillar_card(
                    IconName::Cpu,
                    "Local models, your own keys, or Pro",
                    "Run models offline on your GPU or CPU, plug in your own key for 31 AI providers, or add Gestu Pro for managed AI.",
                    palette,
                )),
        )
        .into_any_element()
}

fn render_privacy_step(
    draft: &OnboardingDraft,
    palette: &GestuPalette,
    on_draft: &OnboardingDraftCallback,
) -> AnyElement {
    let cb_local = on_draft.clone();
    let cb_hybrid = on_draft.clone();
    let cb_updates = on_draft.clone();
    let d_local = draft.with_total_privacy(true);
    let d_hybrid = draft.with_total_privacy(false);
    let d_updates = draft.with_auto_update_check(!draft.auto_update_check);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(step_header(
            "Choose your privacy boundary",
            "Total Privacy Mode hard-blocks every outbound cloud request, web search/fetch, and remote MCP server.",
            palette,
        ))
        .child(choice_card(
            "onboarding-privacy-hybrid",
            IconName::Globe,
            "Hybrid Local + Cloud",
            None,
            "Use local tools and models alongside cloud providers or Gestu Pro whenever you choose.",
            !draft.total_privacy,
            palette,
            move |cx| {
                set_mode(ModelRunMode::Hybrid);
                cb_hybrid(d_hybrid.clone(), cx);
            },
        ))
        .child(choice_card(
            "onboarding-privacy-total",
            IconName::ShieldCheck,
            "Total Privacy Mode",
            Some("100% Offline"),
            "Zero outbound network traffic. Restricts inference strictly to local GGUF / loopback servers and stdio tools.",
            draft.total_privacy,
            palette,
            move |cx| {
                set_mode(ModelRunMode::Local);
                cb_local(d_local.clone(), cx);
            },
        ))
        .child(choice_card(
            "onboarding-auto-update",
            IconName::RefreshCw,
            "Automatic update checks",
            Some("Optional"),
            "Once a day Gestu quietly checks for a new version and shows a badge when one is ready. Downloads always need your tap.",
            draft.auto_update_check,
            palette,
            move |cx| {
                cb_updates(d_updates.clone(), cx);
            },
        ))
        .into_any_element()
}

fn render_voice_step(
    draft: &OnboardingDraft,
    palette: &GestuPalette,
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
        .gap(px(14.0))
        .child(step_header(
            "Voice & Dictation on Windows",
            "Gestu uses native Windows speech synthesis and dictation right on your PC — no audio leaves your device.",
            palette,
        ))
        .child(choice_card(
            "onboarding-voice-off",
            IconName::MessageSquare,
            "Quiet Text Mode",
            Some("Default"),
            "Read replies silently in chat. You can still click the microphone or start hands-free voice anytime.",
            !draft.read_replies_aloud,
            palette,
            move |cx| cb_off(d_off.clone(), cx),
        ))
        .child(choice_card(
            "onboarding-voice-on",
            IconName::Volume2,
            "Read Replies Aloud",
            Some("Hands-Free"),
            "Automatically speak completed assistant answers using your selected Windows TTS voice and speed.",
            draft.read_replies_aloud,
            palette,
            move |cx| cb_on(d_on.clone(), cx),
        ))
        .into_any_element()
}

fn render_model_step(
    draft: &OnboardingDraft,
    extras: OnboardingUiExtras,
    palette: &GestuPalette,
    line: gpui_kit::Hsla,
    on_draft: &OnboardingDraftCallback,
) -> AnyElement {
    let cb_local = on_draft.clone();
    let cb_hybrid = on_draft.clone();
    let cb_cloud = on_draft.clone();
    let d_local = draft.with_prefer_local(true);
    let d_hybrid = draft.with_prefer_local(false);
    let d_cloud = draft.with_prefer_local(false);
    let sem = GestuSemantics::for_palette(palette);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(step_header(
            "Pick how you want to run models",
            "Run local GGUF models with llama-server on your GPU/CPU, blend local + cloud, or bring your own API keys.",
            palette,
        ))
        // Local / Hybrid / Cloud mode cards
        .child(choice_card(
            "onboarding-model-local",
            IconName::Cpu,
            "Local AI on this PC",
            Some("Recommended"),
            "Run .gguf models in place with GPU offload, Flash Attention, and KV-cache quantization.",
            extras.mode == ModelRunMode::Local,
            palette,
            move |cx| {
                set_mode(ModelRunMode::Local);
                cb_local(d_local.clone(), cx);
            },
        ))
        .child(choice_card(
            "onboarding-model-hybrid",
            IconName::Layers,
            "Hybrid Local + Cloud",
            None,
            "Keep private tasks on a local model while tapping Gestu Pro or frontier APIs when needed.",
            extras.mode == ModelRunMode::Hybrid && !draft.prefer_local,
            palette,
            move |cx| {
                set_mode(ModelRunMode::Hybrid);
                cb_hybrid(d_hybrid.clone(), cx);
            },
        ))
        .child(choice_card(
            "onboarding-model-cloud",
            IconName::Cloud,
            "Cloud AI / Bring Your Own Key",
            Some("31 Providers"),
            "Connect OpenAI, Anthropic, Gemini, DeepSeek or OpenRouter with your own key, or subscribe to Gestu Pro.",
            extras.mode == ModelRunMode::Cloud && !draft.prefer_local,
            palette,
            move |cx| {
                set_mode(ModelRunMode::Cloud);
                cb_cloud(d_cloud.clone(), cx);
            },
        ))
        .when(!draft.prefer_local && !draft.total_privacy, |el| {
            el.child(
                div()
                    .w_full()
                    .pt(px(2.0))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("OPTIONAL STARTER PROVIDER"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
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
                                    .px(px(11.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .border_1()
                                    .border_color(if selected {
                                        argb_alpha(palette.secondary, 0.60)
                                    } else {
                                        line
                                    })
                                    .bg(if selected {
                                        argb_to_hsla(palette.secondary_container)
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
                                        argb_to_hsla(palette.on_secondary_container)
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
        // Free vs Pro comparison card styled with pro_glow_card_plate
        .child(
            pro_glow_card_plate(palette)
                .w_full()
                .p(px(14.0))
                .flex()
                .flex_row()
                .gap(px(14.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child("Free Forever"),
                        )
                        .child(plan_bullet(
                            "Unlimited local GGUF & BYOK keys",
                            sem.status_ok,
                            palette,
                        ))
                        .child(plan_bullet(
                            "Today focus, Studio & Harness IDE",
                            sem.status_ok,
                            palette,
                        )),
                )
                .child(
                    div()
                        .w(px(1.0))
                        .bg(argb_alpha(palette.primary, 0.25)),
                )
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
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.primary))
                                        .child("Gestu Pro"),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(GestuRadius::SNUG))
                                        .bg(argb_to_hsla(palette.primary_container))
                                        .text_size(px(9.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(argb_to_hsla(palette.on_primary_container))
                                        .child("OPTIONAL"),
                                ),
                        )
                        .child(plan_bullet(
                            "Managed frontier models + thinking levels",
                            palette.primary,
                            palette,
                        ))
                        .child(plan_bullet(
                            "Higher cloud quotas & priority updates",
                            palette.primary,
                            palette,
                        )),
                ),
        )
        .into_any_element()
}

fn plan_bullet(text: &'static str, dot_col: u32, palette: &GestuPalette) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(icon(IconName::Check, px(12.0), argb_to_hsla(dot_col)))
        .child(
            div()
                .text_size(px(11.5))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(text),
        )
}

fn render_ready_step(
    draft: &OnboardingDraft,
    extras: OnboardingUiExtras,
    palette: &GestuPalette,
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
    let model_summary = if draft.prefer_local || extras.mode == ModelRunMode::Local {
        "Local GGUF Engine (llama-server)".to_string()
    } else if let Some(prov) = &draft.api_key_provider {
        format!(
            "{} ({prov})",
            if extras.mode == ModelRunMode::Hybrid {
                "Hybrid"
            } else {
                "Cloud / BYOK"
            }
        )
    } else if extras.mode == ModelRunMode::Hybrid {
        "Hybrid Local + Cloud".to_string()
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
            "Here is your starting configuration. Every setting stays editable anytime.",
            palette,
        ))
        .child(
            card_plate(palette)
                .w_full()
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap(px(12.0))
                .child(summary_row(
                    IconName::Compass,
                    "Workspace Depth",
                    extras.depth.label(),
                    palette,
                ))
                .child(summary_row(
                    IconName::ShieldCheck,
                    "Privacy",
                    privacy_summary,
                    palette,
                ))
                .child(summary_row(
                    IconName::Volume2,
                    "Voice",
                    voice_summary,
                    palette,
                ))
                .child(summary_row(
                    IconName::Cpu,
                    "Models",
                    &model_summary,
                    palette,
                )),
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
                .font_family("Cinzel")
                .text_size(px(22.0))
                .font_weight(FontWeight::BOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(title.to_string()),
        )
        .child(accent_rule(palette, 48.0))
        .child(
            div()
                .pt(px(2.0))
                .text_size(px(13.0))
                .line_height(px(19.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(subtitle.to_string()),
        )
}

fn depth_card(
    id: &'static str,
    glyph: IconName,
    title: &'static str,
    body: &'static str,
    selected: bool,
    palette: &GestuPalette,
    on_select: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .flex_1()
        .min_w_0()
        .p(px(14.0))
        .rounded(px(GestuRadius::CARD))
        .border_1()
        .border_color(if selected {
            argb_to_hsla(palette.secondary)
        } else {
            argb_to_hsla(palette.outline_variant)
        })
        .bg(if selected {
            argb_to_hsla(palette.secondary_container)
        } else {
            argb_to_hsla(palette.surface_container)
        })
        .hover(|s| s.opacity(0.95))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .on_click(move |_, _, cx| on_select(cx))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(row_icon_tile(palette, glyph))
                .child(selection_indicator(selected, palette)),
        )
        .child(
            div()
                .text_size(px(14.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(if selected {
                    palette.on_secondary_container
                } else {
                    palette.on_background
                }))
                .child(title),
        )
        .child(
            div()
                .text_size(px(12.0))
                .line_height(px(17.5))
                .text_color(argb_to_hsla(if selected {
                    palette.on_secondary_container
                } else {
                    palette.on_surface_variant
                }))
                .child(body),
        )
}

fn pillar_card(
    glyph: IconName,
    title: &str,
    body: &str,
    palette: &GestuPalette,
) -> impl IntoElement {
    card_plate(palette)
        .w_full()
        .p(px(14.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::MD))
        .child(row_icon_tile(palette, glyph))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .line_height(px(17.5))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(body.to_string()),
                ),
        )
}

#[allow(clippy::too_many_arguments)]
fn choice_card(
    id: &'static str,
    glyph: IconName,
    title: &str,
    badge: Option<&'static str>,
    description: &str,
    selected: bool,
    palette: &GestuPalette,
    on_select: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .w_full()
        .p(px(15.0))
        .rounded(px(GestuRadius::CARD))
        .border_1()
        .border_color(if selected {
            argb_to_hsla(palette.secondary)
        } else {
            argb_to_hsla(palette.outline_variant)
        })
        .bg(if selected {
            argb_to_hsla(palette.secondary_container)
        } else {
            argb_to_hsla(palette.surface_container)
        })
        .hover(|s| s.opacity(0.95))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .on_click(move |_, _, cx| {
            on_select(cx);
            cx.refresh_windows();
        })
        .child(row_icon_tile(palette, glyph))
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
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(if selected {
                                    palette.on_secondary_container
                                } else {
                                    palette.on_background
                                }))
                                .child(title.to_string()),
                        )
                        .when_some(badge, |row, b| {
                            row.child(
                                div()
                                    .px(px(7.0))
                                    .py(px(1.5))
                                    .rounded(px(GestuRadius::SNUG))
                                    .bg(argb_to_hsla(palette.primary_container))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_primary_container))
                                    .child(b),
                            )
                        }),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .line_height(px(18.0))
                        .text_color(argb_to_hsla(if selected {
                            palette.on_secondary_container
                        } else {
                            palette.on_surface_variant
                        }))
                        .child(description.to_string()),
                ),
        )
        .child(selection_indicator(selected, palette))
}

fn selection_indicator(selected: bool, palette: &GestuPalette) -> impl IntoElement {
    div()
        .w(px(22.0))
        .h(px(22.0))
        .flex_shrink_0()
        .rounded(px(GestuRadius::PILL))
        .border_1()
        .border_color(if selected {
            argb_to_hsla(palette.secondary)
        } else {
            argb_to_hsla(palette.outline)
        })
        .bg(if selected {
            argb_to_hsla(palette.secondary)
        } else {
            argb_alpha(palette.background, 0.0)
        })
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |d| {
            d.child(icon(
                IconName::Check,
                px(13.0),
                argb_to_hsla(palette.on_secondary),
            ))
        })
}

fn summary_row(
    glyph: IconName,
    label: &str,
    value: &str,
    palette: &GestuPalette,
) -> impl IntoElement {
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
                .gap(px(10.0))
                .child(row_icon_tile(palette, glyph))
                .child(
                    div()
                        .text_size(px(13.0))
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child(label.to_string()),
                ),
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
        assert_eq!(
            OnboardingStep::Welcome.next(),
            Some(OnboardingStep::Privacy)
        );
        assert_eq!(OnboardingStep::Privacy.next(), Some(OnboardingStep::Voice));
        assert_eq!(
            OnboardingStep::Voice.next(),
            Some(OnboardingStep::ModelSetup)
        );
        assert_eq!(
            OnboardingStep::ModelSetup.next(),
            Some(OnboardingStep::Ready)
        );
        assert_eq!(OnboardingStep::Ready.next(), None);
        assert_eq!(
            OnboardingStep::Ready.prev(),
            Some(OnboardingStep::ModelSetup)
        );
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
