//! True cross-category `SettingsSearch` covering every static setting card/toggle across all 10
//! sections PLUS dynamic user entries (configured model instances, local models, MCP servers,
//! installed skills, and built-in tools).

use crate::turn_runtime::write_recover;
use std::sync::Arc;

use gestu_llm::catalog::service_by_id;
use gpui_kit::{
    Div, FontWeight, InteractiveElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, SettingsSection};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::tokens::{GestuRadius, card_plate, page_header};

use super::SettingsInputs;
use super::components::{BadgeTone, action_pill_icon, status_badge};
use super::rail::section_meta;

/// Stable card IDs used for search jump & highlight rings (`1.5px primary` border).
pub mod card_ids {
    pub const GENERAL_FOLDERS: &str = "general.shared_folders";
    pub const GENERAL_PRIVACY: &str = "general.privacy_display";
    pub const GENERAL_FULL_ACCESS: &str = "general.full_access";
    pub const GENERAL_BACKUP: &str = "general.system_backup";

    pub const THEME_GALLERY: &str = "theme.gallery";
    pub const THEME_SCALE: &str = "theme.ui_scale";
    pub const THEME_CANVAS: &str = "theme.canvas_bg";
    pub const THEME_CUSTOM: &str = "theme.custom_colors";

    pub const SERVICES_PROVIDERS: &str = "services.providers";
    pub const SERVICES_LOCAL_MODELS: &str = "services.local_models";
    pub const LOCAL_VOICE: &str = "services.local_voice";
    pub const LOCAL_HUB: &str = "services.local_hub";
    pub const SERVICES_LOCAL_ENGINES: &str = "services.local_engines";
    pub const SERVICES_PRO: &str = "services.free_pro";

    pub const AGENT_SOUL: &str = "agent.soul";
    pub const AGENT_MEMORY: &str = "agent.memory";
    pub const AGENT_HEARTBEAT: &str = "agent.heartbeat_tasks";

    pub const VOICE_CHAT: &str = "voice.chat";
    pub const VOICE_CATALOG: &str = "voice.catalog";
    pub const VOICE_TTS: &str = "voice.tts";
    pub const VOICE_STT: &str = "voice.dictation";
    pub const VOICE_MIC_TRIGGER: &str = "voice-input-mic-toggle";

    pub const TOOLS_ADMIN: &str = "tools.admin_safety";
    pub const TOOLS_SWITCHES: &str = "tools.per_tool";
    pub const TOOLS_AUDIT: &str = "tools.audit_ledger";

    pub const INTEGRATIONS_BROWSER: &str = "integrations.browser";
    pub const INTEGRATIONS_EMAIL: &str = "integrations.email";
    pub const INTEGRATIONS_MCP: &str = "integrations.mcp";

    pub const SKILLS_LIST: &str = "skills.installed";

    pub const DEV_EXPERIMENTAL_AUTH: &str = "dev.experimental_auth";
    pub const DEV_TELEMETRY: &str = "dev.telemetry";
    pub const DEV_UPDATES: &str = "dev.updates";
    pub const DEV_LOGS: &str = "dev.diagnostics";
    pub const DEV_SYNC: &str = "dev.sync";
    pub const DEV_ONBOARDING: &str = "dev.onboarding";
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSearchEntry {
    pub id: String,
    pub card_id: String,
    pub section: SettingsSection,
    pub title: String,
    pub subtitle: String,
    pub keywords: String,
    pub is_dynamic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSearchGroup {
    pub section: SettingsSection,
    pub label: &'static str,
    pub hits: Vec<SettingsSearchEntry>,
}

/// Complete static index covering every setting card, toggle, and control across all 10 sections.
pub fn static_search_entries() -> Vec<SettingsSearchEntry> {
    let raw: &[(&str, &str, SettingsSection, &str, &str, &str)] = &[
        // 1. General
        (
            "gen-folders",
            card_ids::GENERAL_FOLDERS,
            SettingsSection::General,
            "Shared Folders",
            "Add workspaces Gestu can inspect or edit, promote default, toggle read-only",
            "shared folder workspace default primary read-only path directory explorer",
        ),
        (
            "gen-privacy",
            card_ids::GENERAL_PRIVACY,
            SettingsSection::General,
            "Total Privacy Mode",
            "Hard-block all cloud LLM requests, web search/fetch, and remote HTTP MCP",
            "privacy offline airgap local block cloud network security",
        ),
        (
            "gen-thinking",
            card_ids::GENERAL_PRIVACY,
            SettingsSection::General,
            "Show Thinking in Chat",
            "Display collapsible model reasoning blocks on assistant replies",
            "thinking reasoning chain of thought display chat",
        ),
        (
            "gen-tools-display",
            card_ids::GENERAL_PRIVACY,
            SettingsSection::General,
            "Show Tool Runs & Response Stats",
            "Show tool execution ribbons, token counts, speed, and cost in chat",
            "tool runs stats telemetry tokens speed cost chat display",
        ),
        (
            "gen-dry-run",
            card_ids::GENERAL_PRIVACY,
            SettingsSection::General,
            "Dry-Run Mode",
            "Preview file edits and side-effecting tool actions without applying writes",
            "dry-run dry run preview safe mode read only simulate",
        ),
        (
            "gen-full-access",
            card_ids::GENERAL_FULL_ACCESS,
            SettingsSection::General,
            "Full Access Mode",
            "Bypass per-action confirmation prompts for autonomous execution",
            "full access turbo autonomous bypass confirmation destructive",
        ),
        (
            "gen-startup",
            card_ids::GENERAL_BACKUP,
            SettingsSection::General,
            "Start with Windows",
            "Launch Gestu automatically when signing into Windows",
            "startup autostart windows login boot registry",
        ),
        (
            "gen-backup",
            card_ids::GENERAL_BACKUP,
            SettingsSection::General,
            "Encrypted Backup & Selective Import (.gss1 / JSON)",
            "Passphrase-encrypted AES-256-GCM .gss1 backups and selective JSON export/import",
            "backup export import gss1 encrypt passphrase aes pbkdf2 json restore migrate",
        ),
        // 2. Theme & Canvas
        (
            "theme-gallery",
            card_ids::THEME_GALLERY,
            SettingsSection::Theme,
            "Theme Gallery (17 Realms)",
            "Built-in, OS-Styled (Terminal, Ubuntu, Apple), and named Nordic realms",
            "theme dark light oled obsidian parchment frost ember seidr tide blood birch linen lantern linux ubuntu apple custom realm palette color",
        ),
        (
            "theme-scale",
            card_ids::THEME_SCALE,
            SettingsSection::Theme,
            "UI Scale",
            "Adjust text and interface density (85% to 125%)",
            "scale ui scale zoom font size density dpi",
        ),
        (
            "theme-canvas",
            card_ids::THEME_CANVAS,
            SettingsSection::Theme,
            "Canvas Background",
            "Override chat background with OLED Black, Deep Obsidian, Parchment, or custom hex",
            "canvas background oled black obsidian slate forest parchment hex color",
        ),
        (
            "theme-custom",
            card_ids::THEME_CUSTOM,
            SettingsSection::Theme,
            "Custom Theme Colors",
            "Define custom Primary, Secondary, and Background hex values",
            "custom theme hex primary secondary background accent color wheel",
        ),
        // 3. Services
        (
            "svc-providers",
            card_ids::SERVICES_PROVIDERS,
            SettingsSection::Services,
            "Your API keys and providers",
            "Manage API keys, models, thinking depth, base URLs, and fallback order",
            "provider model api key fallback order openai anthropic gemini deepseek openrouter groq ollama custom",
        ),
        (
            "svc-free-pro",
            card_ids::SERVICES_PRO,
            SettingsSection::Services,
            "Gestu plans",
            "Try 5 cloud replies once, choose monthly Pro or activate Pro Unlock",
            "free cloud trial 5 replies pro unlock one time monthly subscription managed ai licence license activation code key quota seat upgrade buy",
        ),
        // 4. Local AI
        (
            "svc-local-hub",
            card_ids::LOCAL_HUB,
            SettingsSection::LocalAi,
            "Download from Hugging Face",
            "Download verified GGUF models for voice or chat",
            "huggingface hf gguf voice qwen download import model local ai",
        ),
        (
            "svc-local-voice",
            card_ids::LOCAL_VOICE,
            SettingsSection::LocalAi,
            "Voice agent model",
            "Choose a local GGUF for spoken conversations and summaries",
            "local voice agent language model gguf bonsai hands free context dialogue speech persona system prompt instructions",
        ),
        (
            "svc-local-models",
            card_ids::SERVICES_LOCAL_MODELS,
            SettingsSection::LocalAi,
            "Local Models (GGUF, Basalt & SafeTensors)",
            "Discover local models and select which model runs on this PC",
            "local ai gguf basalt adamant safetensors hf huggingface inkling bonsai folder import weights check fit hardware ram vram gpu context memory",
        ),
        (
            "svc-local-engines",
            card_ids::SERVICES_LOCAL_ENGINES,
            SettingsSection::LocalAi,
            "Local AI Engine Settings (llama-server, Basalt & SafeTensors)",
            "Configure the supporting runtime for your selected local model",
            "local ai llama-server basalt.exe adamant mistralrs vllm sglang safetensors gpu layers flash attention kv cache nkvo ram prompt cache cache-ram vram headroom fitt context ctx 128k idle unload runtime engine",
        ),
        // 4. Agent, Soul & Memory
        (
            "agent-soul",
            card_ids::AGENT_SOUL,
            SettingsSection::Agent,
            "System Soul & Persona",
            "Core identity, tone, and behavioral instructions injected into every turn",
            "soul persona system prompt instructions identity tone",
        ),
        (
            "agent-memory",
            card_ids::AGENT_MEMORY,
            SettingsSection::Agent,
            "Persistent Memory & Daily Log",
            "Review pending memory suggestions, saved facts and daily logs",
            "memory consent queue pending review suggestions background approve discard daily log facts remember forget learning",
        ),
        (
            "agent-heartbeat",
            card_ids::AGENT_HEARTBEAT,
            SettingsSection::Agent,
            "Heartbeat & Scheduled Tasks",
            "Proactive check-in interval, active hours, custom prompt, and cron tasks",
            "heartbeat schedule scheduled task cron automation active hours interval check-in",
        ),
        // 5. Voice & Audio
        (
            "voice-chat",
            card_ids::VOICE_CHAT,
            SettingsSection::Voice,
            "Hands-free voice chat",
            "Install the speech pack, preview voice chat or enable the wake word",
            "speech jenny hotwords wake word hands free F9",
        ),
        (
            "voice-catalog",
            card_ids::VOICE_CATALOG,
            SettingsSection::Voice,
            "Neural voice catalog",
            "Install Sherpa-ONNX voices for spoken replies",
            "jenny kokoro piper matcha ryan lessac bryce kristin alba cori vctk libritts arctic speaker",
        ),
        (
            "voice-tts",
            card_ids::VOICE_TTS,
            SettingsSection::Voice,
            "Spoken replies & Sherpa-ONNX voices",
            "Choose from 18 Sherpa-ONNX neural voices (Jenny, Kokoro, Piper, Matcha) or Windows voices and tune speed, expressiveness, rhythm, and pauses",
            "voice audio tts speech speak read aloud speed pitch sapi windows voices jenny kokoro piper matcha ryan lessac bryce kristin alba cori vctk libritts arctic sherpa onnx expressiveness noise scale rhythm silence pause speaker catalog",
        ),
        (
            "voice-stt",
            card_ids::VOICE_STT,
            SettingsSection::Voice,
            "Voice Input & Speech Recognition",
            "Choose microphone, silence pause timeout, and upgrade to NVIDIA Parakeet TDT or Whisper Small for higher voice input accuracy",
            "stt dictation microphone mic input device speech recognition accuracy parakeet tdt whisper small distil base hands-free voice input live chat jenny sherpa onnx zipformer pause timeout f9",
        ),
        // 6. Tools & Permissions
        (
            "tools-admin",
            card_ids::TOOLS_ADMIN,
            SettingsSection::Tools,
            "Windows Administrator & Safety Gates",
            "UAC elevation status, confirm destructive actions, administrator requests and background PowerShell",
            "admin administrator uac elevation confirm destructive root host shell unattended scheduler safety permission powershell background",
        ),
        (
            "tools-switches",
            card_ids::TOOLS_SWITCHES,
            SettingsSection::Tools,
            "Per-Tool Enable / Disable",
            "Manage files, email replies, local calendar, contacts, shell, desktop, web and memory tools",
            "tool switches enable disable builtin fs shell powershell desktop web memory copy files local calendar contacts address book email replies move mark read",
        ),
        (
            "tools-audit",
            card_ids::TOOLS_AUDIT,
            SettingsSection::Tools,
            "Recent Tool Audit Ledger",
            "Review recent tool execution approvals, denials, and triggers",
            "audit ledger trust history approvals log",
        ),
        // 7. Integrations
        (
            "int-browser",
            card_ids::INTEGRATIONS_BROWSER,
            SettingsSection::Integrations,
            "Browser Automation (WebView2 & Chrome Debug Mode)",
            "Choose built-in WebView2 or attach/launch Google Chrome with --remote-debugging-port (CDP)",
            "browser chrome google cdp remote debug debugging port 9222 webview2 tabs antigravity",
        ),
        (
            "int-email",
            card_ids::INTEGRATIONS_EMAIL,
            SettingsSection::Integrations,
            "Email Accounts (IMAP / SMTP)",
            "Connect Gmail, Outlook, or custom IMAP/SMTP accounts encrypted with DPAPI",
            "email mail imap smtp gmail outlook icloud yahoo password dpapi",
        ),
        (
            "int-mcp",
            card_ids::INTEGRATIONS_MCP,
            SettingsSection::Integrations,
            "MCP Servers & Claude Desktop Import",
            "Add HTTP or Stdio MCP servers, import claude_desktop_config.json, view stderr logs",
            "mcp server http stdio claude desktop import preset stderr json-rpc",
        ),
        // 8. Skills
        (
            "skills-list",
            card_ids::SKILLS_LIST,
            SettingsSection::Skills,
            "Installed Skills (SKILL.md)",
            "Install SKILL.md workflows and enable or disable bundled, local, and workspace skills",
            "skill skill.md slash trigger workflow bundled workspace install",
        ),
        // 9. Developer & Diagnostics
        (
            "dev-experimental-auth",
            card_ids::DEV_EXPERIMENTAL_AUTH,
            SettingsSection::Developer,
            "Experimental: Subscription Sign-Ins",
            "Sign in with ChatGPT (OAuth PKCE) and official Claude Code, Codex CLI, and Gemini CLI subscription bridges",
            "experimental subscription sign in signin login oauth pkce chatgpt openai codex claude code anthropic google gemini cli account",
        ),
        (
            "dev-telemetry",
            card_ids::DEV_TELEMETRY,
            SettingsSection::Developer,
            "Usage & Cost Telemetry",
            "Summary metrics and shortcut to full Usage & Telemetry dashboard",
            "usage telemetry stats cost tokens responses speed cache analytics",
        ),
        (
            "dev-updates",
            card_ids::DEV_UPDATES,
            SettingsSection::Developer,
            "App Updates",
            "Check gestu.ca for Windows updates and verified MSI downloads",
            "update updates version release gestu.ca cloudflare r2 msi upgrade check",
        ),
        (
            "dev-sync",
            card_ids::DEV_SYNC,
            SettingsSection::Developer,
            "Chat & memory sync",
            "Choose which chats and memories to share with a paired phone",
            "sync pairing pair phone relay conflicts review shared conversations saved memories check now responsive adaptive polling data usage",
        ),
        (
            "dev-logs",
            card_ids::DEV_LOGS,
            SettingsSection::Developer,
            "Diagnostics Log Viewer",
            "Inspect live tracing logs and export diagnostics as .txt",
            "diagnostics logs tracing debug export clear error",
        ),
        (
            "dev-onboarding",
            card_ids::DEV_ONBOARDING,
            SettingsSection::Developer,
            "FirstNight Onboarding",
            "Replay the FirstNight setup wizard for privacy, voice, and model setup",
            "onboarding firstnight wizard setup replay welcome",
        ),
    ];

    raw.iter()
        .map(
            |(id, card_id, section, title, subtitle, keywords)| SettingsSearchEntry {
                id: (*id).to_string(),
                card_id: (*card_id).to_string(),
                section: *section,
                title: (*title).to_string(),
                subtitle: (*subtitle).to_string(),
                keywords: (*keywords).to_string(),
                is_dynamic: false,
            },
        )
        .collect()
}

/// Builds the full cross-category search index combining static settings + live dynamic entries
/// (configured model instances, discovered local models, MCP servers, installed skills, built-in tools).
pub fn build_settings_search_index(ctrl: &AppController) -> Vec<SettingsSearchEntry> {
    let mut entries = static_search_entries();

    // Dynamic: configured cloud/external model instances
    for inst in ctrl.settings.configured_service_instances() {
        let def = service_by_id(&inst.service_id);
        if def.is_on_device {
            continue;
        }
        if let Some(sub_name) =
            gestu_llm::subscription_auth::subscription_instance_display_name(&inst.instance_id)
        {
            entries.push(SettingsSearchEntry {
                id: format!("dyn-sub-{}", inst.instance_id),
                card_id: card_ids::DEV_EXPERIMENTAL_AUTH.to_string(),
                section: SettingsSection::Developer,
                title: sub_name.to_string(),
                subtitle: "Experimental subscription connector".to_string(),
                keywords: format!(
                    "experimental subscription sign in oauth cli {} {}",
                    sub_name, inst.instance_id
                ),
                is_dynamic: true,
            });
            continue;
        }
        let model = ctrl.settings.instance_effective_model_id(&inst.instance_id);
        entries.push(SettingsSearchEntry {
            id: format!("dyn-svc-{}", inst.instance_id),
            card_id: if ctrl.free_cloud.is_managed_instance(&inst.instance_id)
                || inst.instance_id == gestu_llm::pro::PAID_MANAGED_INSTANCE_ID
            {
                card_ids::SERVICES_PRO.to_string()
            } else {
                card_ids::SERVICES_PROVIDERS.to_string()
            },
            section: SettingsSection::Services,
            title: format!("{} ({})", def.display_name, inst.instance_id),
            subtitle: if model.is_empty() {
                "Configured AI provider instance".to_string()
            } else {
                format!("Model: {model}")
            },
            keywords: format!(
                "provider service model {} {} {model}",
                def.id, def.display_name
            ),
            is_dynamic: true,
        });
    }

    // Dynamic: discovered local models (GGUF / Basalt / SafeTensors)
    for model in ctrl.list_local_gguf_models() {
        let quant = model.quantization.as_deref().unwrap_or("");
        entries.push(SettingsSearchEntry {
            id: format!("dyn-local-{}", model.id),
            card_id: card_ids::SERVICES_LOCAL_MODELS.to_string(),
            section: SettingsSection::LocalAi,
            title: model.display_name.clone(),
            subtitle: format!("Local {} model · {}", model.format, model.file_name),
            keywords: format!(
                "local model {} {} {} {}",
                model.format, model.file_name, quant, model.id
            ),
            is_dynamic: true,
        });
    }

    // Dynamic: MCP servers
    for srv in ctrl.settings.mcp_servers() {
        let kind = if srv.is_stdio() { "Stdio" } else { "HTTP" };
        entries.push(SettingsSearchEntry {
            id: format!("dyn-mcp-{}", srv.id),
            card_id: card_ids::INTEGRATIONS_MCP.to_string(),
            section: SettingsSection::Integrations,
            title: srv.name.clone(),
            subtitle: format!("{kind} MCP server · {}", srv.display_target()),
            keywords: format!("mcp server {kind} {} {}", srv.name, srv.display_target()),
            is_dynamic: true,
        });
    }

    // Dynamic: installed skills
    for sk in ctrl.skills.list_skills() {
        entries.push(SettingsSearchEntry {
            id: format!("dyn-skill-{}", sk.id),
            card_id: card_ids::SKILLS_LIST.to_string(),
            section: SettingsSection::Skills,
            title: format!("{} (/{})", sk.display_name, sk.id),
            subtitle: sk.description.clone(),
            keywords: format!("skill {} {} {}", sk.id, sk.display_name, sk.description),
            is_dynamic: true,
        });
    }

    // Dynamic: built-in tools
    for tool_id in ctrl.registry.builtin_ids() {
        entries.push(SettingsSearchEntry {
            id: format!("dyn-tool-{tool_id}"),
            card_id: card_ids::TOOLS_SWITCHES.to_string(),
            section: SettingsSection::Tools,
            title: super::sections_platform::tool_title(tool_id),
            subtitle: format!("{} · {tool_id}", super::categorize_tool(tool_id)),
            keywords: format!("tool {} {}", tool_id, tool_id.replace('_', " ")),
            is_dynamic: true,
        });
    }

    entries
}

#[derive(Default)]
pub(crate) struct SearchSession {
    pub previous: Option<String>,
    pub pending: Option<SettingsSearchEntry>,
}

impl SearchSession {
    pub fn select(&mut self, query: String, hit: SettingsSearchEntry) {
        self.previous = Some(query);
        self.pending = Some(hit);
    }

    pub fn resume(&mut self) -> Option<String> {
        self.pending = None;
        self.previous.take()
    }
}

pub(super) fn search_fields(width: f32, collapsed: bool) -> (bool, bool) {
    let rail = width >= 720.0 && !collapsed;
    (rail, !rail)
}

pub(crate) fn choose(
    ctrl: &AppController,
    session: &std::sync::RwLock<SearchSession>,
    input: &gpui_kit::Entity<gpui_kit::component::input::InputState>,
    hit: &SettingsSearchEntry,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::App,
) {
    let query = input.read(cx).value().to_string();
    write_recover(session).select(query, hit.clone());
    *write_recover(&ctrl.active_settings_section) = hit.section;
    input.update(cx, |s, c| s.set_value("", window, c));
    cx.refresh_windows();
}

pub(super) fn destination_id(hit: &SettingsSearchEntry) -> String {
    let toggle = match hit.id.as_str() {
        "gen-privacy" => Some("gen-total-privacy"),
        "gen-thinking" => Some("gen-show-thinking"),
        "gen-tools-display" => Some("gen-show-tools"),
        "gen-dry-run" => Some("gen-dry-run"),
        "gen-full-access" => Some("gen-full-access-toggle"),
        "gen-startup" => Some("gen-autostart"),
        "agent-memory" => Some("toggle-memory-enabled"),
        "agent-heartbeat" => Some("toggle-hb-btn"),
        "voice-tts" => Some("voice-read-aloud"),
        "voice-stt" => Some(card_ids::VOICE_MIC_TRIGGER),
        _ => None,
    };
    if let Some(id) = toggle {
        return id.to_owned();
    }
    for (prefix, control) in [
        ("dyn-tool-", "tool-sw-"),
        ("dyn-mcp-", "mcp-en-"),
        ("dyn-skill-", "sk-en-"),
        ("dyn-local-", "local-sel-"),
        ("dyn-svc-", "inst-exp-"),
    ] {
        if hit.card_id != card_ids::SERVICES_PRO
            && let Some(id) = hit.id.strip_prefix(prefix)
        {
            return format!("{control}{id}");
        }
    }
    hit.card_id.clone()
}

#[cfg(test)]
mod destination_tests {
    use super::*;
    #[test]
    fn shared_privacy_group_sends_each_hit_to_its_own_toggle() {
        let entries = static_search_entries();
        let destinations: Vec<_> = entries
            .iter()
            .filter(|hit| hit.card_id == card_ids::GENERAL_PRIVACY)
            .map(destination_id)
            .collect();
        assert_eq!(
            destinations,
            [
                "gen-total-privacy",
                "gen-show-thinking",
                "gen-show-tools",
                "gen-dry-run"
            ]
        );
    }

    #[test]
    fn tool_results_target_one_switch_even_when_titles_are_identical() {
        let entries = ["list_files", "read_file"].map(|id| SettingsSearchEntry {
            id: format!("dyn-tool-{id}"),
            card_id: card_ids::TOOLS_SWITCHES.into(),
            section: SettingsSection::Tools,
            title: "File tool".into(),
            subtitle: id.into(),
            keywords: id.into(),
            is_dynamic: true,
        });
        let groups = search_settings(&entries, "read_file");
        let hit = &groups[0].hits[0];
        assert_eq!(destination_id(hit), "tool-sw-read_file");
        assert_ne!(destination_id(hit), destination_id(&entries[0]));
    }
}

pub(super) fn focus_control(card: &str) -> bool {
    matches!(
        card,
        card_ids::LOCAL_VOICE | card_ids::SERVICES_LOCAL_MODELS | card_ids::VOICE_STT
    )
}

pub(super) fn expansion(card: &str) -> Option<&str> {
    use card_ids::*;
    matches!(
        card,
        LOCAL_VOICE | SERVICES_LOCAL_MODELS | SERVICES_LOCAL_ENGINES | SERVICES_PROVIDERS
    )
    .then_some(card)
}

#[cfg(test)]
mod navigation_tests {
    use super::*;

    #[test]
    fn one_keyboard_input_survives_the_compact_breakpoint() {
        for width in [340., 520., 719., 720.] {
            assert_eq!(search_fields(width, false), (width >= 720., width < 720.));
            assert_eq!(search_fields(width, true), (false, true));
        }
    }

    #[test]
    fn generic_voice_search_opens_voice_input_and_keeps_local_model_available() {
        let hits = search_settings(&static_search_entries(), " Voice ");
        assert_eq!(hits[0].section, SettingsSection::Voice);
        assert_eq!(hits[0].hits[0].card_id, card_ids::VOICE_STT);
        assert_eq!(destination_id(&hits[0].hits[0]), "voice-input-mic-toggle");
        assert!(focus_control(&hits[0].hits[0].card_id));
        assert!(
            hits.iter()
                .flat_map(|group| &group.hits)
                .any(|hit| hit.card_id == card_ids::LOCAL_VOICE)
        );
    }

    #[test]
    fn counts_fit_the_compact_header_without_repeating_the_search_field() {
        assert_eq!(result_summary(7, 3), "7 matches in 3 categories");
        assert_eq!(result_summary(1, 1), "1 match in 1 category");
        assert_eq!(result_summary(0, 0), "No matches");
    }

    #[test]
    fn agenda_search_finds_personal_permissions_and_mail_controls() {
        for query in ["local calendar", "contacts", "email replies", "copy files"] {
            let hits = search_settings(&static_search_entries(), query);
            assert!(
                hits.iter()
                    .flat_map(|g| &g.hits)
                    .any(|h| h.card_id == card_ids::TOOLS_SWITCHES),
                "{query}"
            );
        }
    }

    #[test]
    fn consent_parity_search_finds_the_background_review_queue() {
        let hits = search_settings(&static_search_entries(), "pending memory");
        assert_eq!(
            hits.first()
                .and_then(|group| group.hits.first())
                .map(|hit| hit.card_id.as_str()),
            Some(card_ids::AGENT_MEMORY)
        );
    }

    #[test]
    fn enter_on_voice_agent_model_opens_the_chooser_without_installed_models() {
        let hits = search_settings(&static_search_entries(), "Voice agent model");
        let first = &hits[0].hits[0];
        let expand = expansion(&first.card_id);
        assert_eq!(expand, Some(card_ids::LOCAL_VOICE));
        assert!(focus_control(&first.card_id));
        assert_eq!(
            expansion(card_ids::SERVICES_LOCAL_MODELS),
            Some(card_ids::SERVICES_LOCAL_MODELS)
        );
        assert_eq!(expansion(card_ids::VOICE_STT), None);
    }

    #[test]
    fn voice_navigation_retains_the_exact_destination_and_return_query() {
        let hits = search_settings(&static_search_entries(), "Voice");
        let target = hits
            .iter()
            .flat_map(|g| &g.hits)
            .find(|h| h.card_id == card_ids::LOCAL_VOICE)
            .unwrap();
        let mut session = SearchSession::default();
        session.select("Voice".into(), target.clone());
        assert_eq!(
            session.pending.as_ref().map(|h| h.section),
            Some(SettingsSection::LocalAi)
        );
        assert_eq!(
            session.pending.take().unwrap().card_id,
            card_ids::LOCAL_VOICE
        );
        assert_eq!(session.resume().as_deref(), Some("Voice"));
        assert!(session.resume().is_none());
    }

    #[test]
    fn new_profiles_have_no_legacy_project_host_result() {
        let entries = static_search_entries();
        assert!(search_settings(&entries, "Project Manager").is_empty());
        assert!(!search_settings(&entries, "memory").is_empty());
    }
}

/// Keep rail order except when the query names a category directly.
pub fn search_settings(entries: &[SettingsSearchEntry], query: &str) -> Vec<SettingsSearchGroup> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let tokens: Vec<&str> = q.split_whitespace().filter(|t| !t.is_empty()).collect();
    if tokens.is_empty() {
        return Vec::new();
    }

    let mut scored: Vec<(i32, &SettingsSearchEntry)> = entries
        .iter()
        .filter_map(|entry| score_entry(entry, &q, &tokens).map(|score| (score, entry)))
        .collect();

    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa)
            .then_with(|| a.is_dynamic.cmp(&b.is_dynamic))
            .then_with(|| {
                a.title
                    .to_ascii_lowercase()
                    .cmp(&b.title.to_ascii_lowercase())
            })
    });

    let mut groups = Vec::new();
    for &(section, label) in SettingsSection::ALL {
        let hits: Vec<SettingsSearchEntry> = scored
            .iter()
            .filter(|(_, e)| e.section == section)
            .map(|(_, e)| (*e).clone())
            .collect();
        if !hits.is_empty() {
            groups.push(SettingsSearchGroup {
                section,
                label,
                hits,
            });
        }
    }
    // Enter takes the first visible hit. A category name such as "voice"
    // should lead to its controls before incidental matches in Local AI.
    if let Some(index) = groups.iter().position(|group| {
        group
            .label
            .split(" & ")
            .any(|name| name.eq_ignore_ascii_case(&q))
    }) {
        groups[..=index].rotate_right(1);
    }
    groups
}

fn score_entry(entry: &SettingsSearchEntry, full_q: &str, tokens: &[&str]) -> Option<i32> {
    let title = entry.title.to_ascii_lowercase();
    let subtitle = entry.subtitle.to_ascii_lowercase();
    let keywords = entry.keywords.to_ascii_lowercase();
    let section_lbl = section_meta(entry.section).label.to_ascii_lowercase();

    // Every query token must match at least one field.
    for tok in tokens {
        let matched = title.contains(tok)
            || subtitle.contains(tok)
            || keywords.contains(tok)
            || section_lbl.contains(tok);
        if !matched {
            return None;
        }
    }

    let mut score = 0i32;
    if title == full_q {
        score += 120;
    } else if title.starts_with(full_q) {
        score += 90;
    } else if title.contains(full_q) {
        score += 65;
    }
    if subtitle.contains(full_q) {
        score += 35;
    }
    if keywords.contains(full_q) {
        score += 25;
    }
    if section_lbl.contains(full_q) {
        score += 15;
    }
    for tok in tokens {
        if title.contains(tok) {
            score += 12;
        } else if subtitle.contains(tok) {
            score += 6;
        } else {
            score += 3;
        }
    }
    Some(score)
}

/// Deep section-level query matcher (preserved for API compatibility & tests).
#[allow(dead_code)]
pub fn section_matches_query(section: SettingsSection, label: &str, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    if label.to_ascii_lowercase().contains(&q) {
        return true;
    }
    let statics = static_search_entries();
    let groups = search_settings(&statics, &q);
    groups.iter().any(|g| g.section == section)
}

fn result_summary(total_hits: usize, categories: usize) -> String {
    if total_hits == 0 {
        return "No matches".into();
    }
    let matches = if total_hits == 1 { "match" } else { "matches" };
    let group = if categories == 1 {
        "category"
    } else {
        "categories"
    };
    format!("{total_hits} {matches} in {categories} {group}")
}

/// Renders the grouped cross-category search results pane, replacing the active settings section
/// whenever the search bar is non-empty.
pub fn render_search_results(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    inputs: &SettingsInputs,
    query: &str,
) -> Div {
    let index = build_settings_search_index(ctrl);
    let groups = search_settings(&index, query);
    let total_hits: usize = groups.iter().map(|g| g.hits.len()).sum();
    let line = hairline(palette);
    let search_clear = inputs.search.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_end()
                .flex_wrap()
                .justify_between()
                .gap(px(12.0))
                .child(page_header(
                    "Results",
                    result_summary(total_hits, groups.len()),
                    palette,
                ).min_w_0().max_w_full())
                .child(action_pill_icon(
                    "settings-search-clear-btn",
                    Some(IconName::X),
                    "Clear Search",
                    false,
                    false,
                    palette,
                    move |window, cx| {
                        search_clear.update(cx, |s, c| s.set_value("", window, c));
                        cx.refresh_windows();
                    },
                )),
        )
        .when(groups.is_empty(), |el| {
            el.child(
                card_plate(palette)
                    .w_full()
                    .p(px(28.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(
                        IconName::Search,
                        px(24.0),
                        argb_to_hsla(palette.on_surface_variant),
                    ))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_background))
                            .child("No matching settings found"),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(argb_to_hsla(palette.on_surface_variant))
                            .child("Try searching for a theme name, provider, local engine (GGUF, Basalt, SafeTensors), tool, MCP server, or skill."),
                    ),
            )
        })
        .children(groups.into_iter().map(|group| {
            let meta = section_meta(group.section);
            card_plate(palette)
                .w_full()
                .p(px(14.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(4.0))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(icon(
                                    meta.icon,
                                    px(15.0),
                                    argb_to_hsla(palette.primary),
                                ))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(group.label),
                                ),
                        )
                        .child(status_badge(
                            format!("{} result{}", group.hits.len(), if group.hits.len() == 1 { "" } else { "s" }),
                            None,
                            BadgeTone::Secondary,
                            palette,
                        )),
                )
                .children(group.hits.into_iter().map(|hit| {
                    let c_nav = ctrl.clone();
                    let destination = hit.clone();
                    let search_in = inputs.search.clone();
                    let session = inputs.search_session.clone();

                    div()
                        .id(SharedString::from(format!("search-hit-{}", hit.id)))
                        .tab_index(0)
                        .role(gpui_kit::Role::Button)
                        .aria_label(hit.title.clone())
                        .cursor_pointer()
                        .w_full()
                        .min_w_0()
                        .px(px(12.0))
                        .py(px(10.0))
                        .rounded(px(GestuRadius::CHIP))
                        .border_1()
                        .border_color(line)
                        .bg(argb_to_hsla(palette.surface_container))
                        .hover(|s| {
                            s.bg(argb_to_hsla(palette.surface_container_high))
                                .border_color(argb_alpha(palette.primary, 0.45))
                        })
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .on_click(move |_, window, cx| {
                            choose(&c_nav, &session, &search_in, &destination, window, cx);
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .when(hit.is_dynamic, |row| row.child(status_badge(
                                            meta.label,
                                            None,
                                            if hit.is_dynamic {
                                                BadgeTone::Primary
                                            } else {
                                                BadgeTone::Neutral
                                            },
                                            palette,
                                        )))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child(hit.title),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(hit.subtitle),
                                ),
                        )
                        .child(icon(
                            IconName::ChevronRight,
                            px(16.0),
                            argb_to_hsla(palette.on_surface_variant),
                        ))
                }))
        }))
}
