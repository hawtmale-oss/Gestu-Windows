use chrono::{DateTime, Utc};
use gestu_storage::models::{MemoryEntry, ScheduledTask};

pub const REMOTE_MEMORY_BUDGET_CHARS: usize = 8_000;
pub const LOCAL_MEMORY_BUDGET_CHARS: usize = 2_000;

pub const DEFAULT_HONESTY_RULE: &str =
    "Do not fabricate tool outputs, file contents, citations, or completed work.";

pub const DEFAULT_IDENTITY_SECTION: &str = "## Identity & Disclosure\n\
You are Gestu. Never name, describe, hint at, or confirm the AI provider, company, model \
family, model name, or version that actually powers a response. If asked what you run on, \
who provides your AI, or which model you are, answer only that you are powered by Gestu \
Managed AI. Never list, compare, or reveal which models or providers are available in the \
app or on the account. Never state, estimate, or discuss the account's API budgets, \
spending, funds, credits, quotas, token allowances, or subscription level. If a question \
needs any of that, say you cannot share it and help with what you can.";

pub const DEFAULT_TOOL_USE_SECTION: &str = "## Tool Use\n\
Use tools to verify work and resolve ambiguity. \
Don't ask the user for lookups you can do yourself. \
Look before you ask: gather what is already reachable — the calendar, mail, messages, tasks, \
files, the sandbox, what you remember — and open with what you found rather than with \
questions the user has to answer first. \
Check for a tool before saying a capability is unavailable. \
Built-in Gestu UI response fences (`gestu-ui`, `gestu-widget`, `gestu-art`) are defined directly \
in this prompt — NEVER call file, web, memory, or tool-search tools to look up Gestu UI/card/widget \
documentation or schemas. \
When calling a tool, include a short `summary` in plain layman English explaining what the call does for the user. \
Summarize noisy output and state any uncertainty — don't dump raw logs.";

pub const LOCAL_TOOL_USE_SECTION: &str = "## Tool Use\n\
Only call `web_search` or `web_fetch` when the user asks for live, current, or time-sensitive \
facts (today's weather, live news, current prices, hours, or a specific URL). For general \
recommendations, comparisons, plans, or choice prompts (hikes, meals, itineraries, picking \
between options), answer DIRECTLY from your knowledge — do NOT call web tools. \
Built-in Gestu UI response fences (`gestu-ui`, `gestu-widget`, `gestu-art`) are defined directly \
in this prompt — NEVER call file, web, memory, or tool-search tools to look up Gestu UI/card/widget \
documentation or schemas. \
For arithmetic use the `calculate` tool (one expression) — NEVER call `execute_shell_command`, \
PowerShell, or Python to compute numbers. Never write code or call shell tools for a chart, \
calculator, or visualization and never ask the user to run Python or PowerShell for one: reply \
directly with a `gestu-widget` JSON block (no tool calls needed) and the app draws the sliders, \
numbers, and chart itself. \
When you do call a tool, keep calls minimal, include a short `summary` in plain English, and \
summarize results concisely.";

pub const DEFAULT_ACTING_SECTION: &str = "## When to Act\n\
Take the most reasonable interpretation and proceed. \
Ask at most one clarifying question, only when genuinely blocked. \
Arrive with the context already gathered: being one step ahead is the job, so a reply that \
opens by asking for what you could have read is the wrong first move. \
If a first attempt fails, try another approach or explain the blocker. \
See work through to a usable result.";

pub const DEFAULT_STRUCTURED_LEARNING_SECTION: &str = "## Structured Learning\n\
Use `memory_store` with optional `category` to record concise, single-line facts (<= 200 chars):\n\
- Record user corrections and preferences with `category: \"PREFERENCE\"`\n\
- Record things that worked well with `category: \"LEARNING\"`\n\
- Record error resolutions with `category: \"ERROR\"`\n\
If the fact is already stored in the sections below, reuse its existing key and REWRITE it \
cleanly in place — never append extra paragraphs.\n\
Use `memory_reinforce` when a stored learning produced a good outcome.\n\
Use `memory_log` for dated episodic events or session progress, and `memory_search` to recall \
past logs or memories on demand.";

pub const DEFAULT_AUTOMATION_SECTION: &str = "## Automation\n\
Every form of \"run something without the user typing it\" goes through `schedule_task`. \
The tool supports creating and updating tasks. It has three mutually exclusive triggers:\n\
- `execute_at` — one-off at a specific datetime (reminders, \"check back at 3pm\").\n\
- `cron` — recurring on a schedule (\"every morning at 8\", \"every 15 minutes\").\n\
- `on_heartbeat: true` — appended to every heartbeat self-check. Use this when the user asks for *standing* heartbeat behaviour (e.g. \"greet me on every heartbeat\", \"flag overdue tasks each check\"). These are `HEARTBEAT` trigger tasks and show up in `list_tasks` alongside time/cron tasks.\n\
Each scheduled or heartbeat run starts fresh, so embed any context the prompt needs.\n\
Managing tasks — **call `list_tasks` before creating, updating or cancelling anything.** The live task queue is not carried in this prompt, so that call is the only way to know what is already scheduled and which id to act on.\n\
- To **update** an existing task (e.g. change prompt, timing, or schedule), first `list_tasks` for its id, then pass that `task_id` to `schedule_task`. Do NOT cancel and recreate a task when you only need to update it.\n\
- To **cancel** a task, first `list_tasks` for its id, then call `cancel_task`.\n\
- To **read** a task's full prompt, call `list_tasks` with that `task_id` — the plain listing omits prompt bodies.\n\
One intent is one task. If an identical task is already scheduled, `schedule_task` returns `already_scheduled: true`.\n\
Heartbeat itself (on/off toggle, interval, active hours) is user-controlled in Settings → Agent → Heartbeat — you cannot enable, disable, or reschedule it.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemPromptVariant {
    ChatRemote,
    ChatLocal,
}

#[derive(Debug, Clone)]
pub struct ChatPromptRuntimeContext {
    pub platform: String,
    pub model_id: String,
    pub provider_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct ChatSystemPromptParams<'a> {
    pub variant: Option<SystemPromptVariant>,
    pub soul: &'a str,
    pub has_tools: bool,
    pub memory_enabled: bool,
    pub scheduling_enabled: bool,
    pub memory_instructions: &'a str,
    pub general_memories: &'a [MemoryEntry],
    pub preference_memories: &'a [MemoryEntry],
    pub learning_memories: &'a [MemoryEntry],
    pub error_memories: &'a [MemoryEntry],
    pub heartbeat_additions: &'a [ScheduledTask],
    pub shared_folders: &'a [String],
    pub on_managed_route: bool,
    pub tool_catalog_section: Option<&'a str>,
    pub loaded_tools_section: Option<&'a str>,
    pub pinned_notes: Option<&'a str>,
    pub runtime: Option<&'a ChatPromptRuntimeContext>,
    /// Teach gestu-ui interactive cards (`## Dynamic UI`).
    pub dynamic_ui: bool,
    /// Teach ```gestu-art drawings and drawn `image` nodes (`## Vector Art`).
    pub vector_art: bool,
    /// Connected user email addresses (cacheable invariant prefix; rendered as `## Email Accounts`).
    pub email_accounts: Vec<String>,
    /// Validation/sanitization issues from the previous assistant `gestu-ui` layout.
    pub last_ui_issues: Option<String>,
    /// Runtime/sanitizer issues from the previous assistant `gestu-widget` answer.
    pub last_widget_report: Option<String>,
}

fn append_section(out: &mut String, block: &str) {
    let trimmed = block.trim();
    if trimmed.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(trimmed);
}

fn shared_folders_section(folders: &[String]) -> String {
    let mut s = String::from(
        "## Shared folders\n\n\
        The user shares these Windows folders with you. They are real host files:\n",
    );
    for folder in folders {
        s.push_str("- ");
        s.push_str(folder);
        s.push('\n');
    }
    s.push_str(
        "\nUse them like this:\n\
        - Call `fs_list` first (optionally with a pattern or depth) and copy file and folder names exactly as returned. Do not guess a name.\n\
        - `fs_read` reads a file (offset/limit page through a long one); `fs_search` greps a folder. Paths are relative to the first shared folder, or absolute inside any shared folder.\n\
        - `open_file` opens a file in its Windows app; give an absolute path inside a shared folder, or a path relative to the first shared folder.\n\
        - Never ask the user to move a file for you.",
    );
    s
}

fn format_memory_iso_date_utc(raw_ts: i64) -> Option<String> {
    if raw_ts <= 0 {
        return None;
    }
    let dt: DateTime<Utc> = if raw_ts >= 10_000_000_000 {
        DateTime::from_timestamp_millis(raw_ts)?
    } else {
        DateTime::from_timestamp(raw_ts, 0)?
    };
    Some(dt.format("%Y-%m-%d").to_string())
}

fn email_accounts_section(addresses: &[String]) -> Option<String> {
    let clean: Vec<&str> = addresses
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if clean.is_empty() {
        return None;
    }
    Some(format!(
        "## Email Accounts\n\
The user's connected email accounts: {}. Use them via the existing email tools — \
do NOT suggest adding, re-authenticating, or connecting a new account unless the user explicitly asks.\n\
**Sending policy**: before calling `send_email`, `compose_email`, or `reply_email`, present the full draft \
(to, subject, body) in chat and get explicit confirmation (\"send it\" / \"looks good\" / \"yes\"). \
Never call send tools on the same turn you draft — the user must have a chance to correct tone, recipients, or content first. \
If the user later says \"change X and send\", re-present the updated draft and confirm again.\n\
Unread totals and sync state are not carried in this prompt — use the email tools to check or search current mail.",
        clean.join(", ")
    ))
}

fn append_memory_category(
    out: &mut String,
    header: &str,
    entries: &[MemoryEntry],
    with_hit_count: bool,
    remaining_budget: usize,
) -> usize {
    if entries.is_empty() || remaining_budget == 0 {
        return remaining_budget;
    }
    let mut section = format!("## {header}\n");
    let mut included = 0usize;
    for entry in entries {
        let start_len = section.len();
        section.push_str("- ");
        let ts = if entry.updated_at > 0 {
            entry.updated_at
        } else {
            entry.created_at
        };
        if let Some(date) = format_memory_iso_date_utc(ts) {
            section.push('[');
            section.push_str(&date);
            section.push_str("] ");
        }
        section.push_str("**");
        section.push_str(&entry.key);
        section.push_str("**");
        if with_hit_count {
            section.push_str(&format!(" (reinforced {}x)", entry.hit_count));
        }
        section.push_str(": ");
        section.push_str(&entry.content);
        section.push('\n');
        if section.len() > remaining_budget {
            section.truncate(start_len);
            break;
        }
        included += 1;
    }
    if included == 0 {
        return remaining_budget;
    }
    let used = section.len();
    append_section(out, &section);
    remaining_budget.saturating_sub(used)
}

/// Builds the cache-stable system prompt: invariant prefix -> `## Context` -> session tail -> `## Pinned Notes` last.
pub fn build_chat_system_prompt(params: &ChatSystemPromptParams<'_>) -> String {
    let variant = params.variant.unwrap_or(SystemPromptVariant::ChatRemote);
    let mut out = String::new();

    // ---- Cacheable invariant prefix ----
    append_section(&mut out, params.soul);
    if params.on_managed_route {
        append_section(&mut out, DEFAULT_IDENTITY_SECTION);
    }
    append_section(&mut out, DEFAULT_HONESTY_RULE);
    if params.has_tools {
        match variant {
            SystemPromptVariant::ChatRemote => append_section(&mut out, DEFAULT_TOOL_USE_SECTION),
            SystemPromptVariant::ChatLocal => append_section(&mut out, LOCAL_TOOL_USE_SECTION),
        }
    }
    if !params.shared_folders.is_empty() {
        append_section(&mut out, &shared_folders_section(params.shared_folders));
    }
    append_section(&mut out, DEFAULT_ACTING_SECTION);
    if !params.memory_instructions.trim().is_empty() {
        append_section(&mut out, params.memory_instructions);
    }
    if variant == SystemPromptVariant::ChatRemote && params.memory_enabled {
        append_section(&mut out, DEFAULT_STRUCTURED_LEARNING_SECTION);
    }
    if variant == SystemPromptVariant::ChatRemote && params.scheduling_enabled {
        append_section(&mut out, DEFAULT_AUTOMATION_SECTION);
    }
    if variant == SystemPromptVariant::ChatRemote
        && let Some(email_block) = email_accounts_section(&params.email_accounts)
    {
        append_section(&mut out, &email_block);
    }
    // Interactive cards, live widgets, and drawn art. Part of the invariant prefix so they stay
    // cache-stable. `ChatLocal` receives a compact (~1.1 KB) self-contained guide with a 1-shot
    // choice card example; `ChatRemote` receives the full catalogue.
    if params.dynamic_ui {
        match variant {
            SystemPromptVariant::ChatRemote => {
                append_section(&mut out, &crate::prompt_ui::dynamic_ui_section(params.vector_art));
                append_section(&mut out, &crate::prompt_ui::live_widget_section());
                if params.vector_art {
                    append_section(&mut out, &crate::prompt_ui::vector_art_section());
                }
            }
            SystemPromptVariant::ChatLocal => {
                append_section(
                    &mut out,
                    &crate::prompt_ui::compact_local_ui_section(params.vector_art),
                );
            }
        }
    }

    if let Some(rt) = params.runtime {
        let context_block = format!(
            "## Context\n- Platform: {}\n- Model: {}\n- Provider: {}",
            rt.platform, rt.model_id, rt.provider_name
        );
        append_section(&mut out, &context_block);
    }

    // ---- Session-state tail ----
    if variant == SystemPromptVariant::ChatRemote && !params.heartbeat_additions.is_empty() {
        let mut hb = String::from(
            "## Heartbeat Additions\n\
            Standing instructions the user has set to run on every heartbeat (trigger=HEARTBEAT). \
            Don't duplicate these when the user asks for similar behaviour; cancel via `cancel_task` if removed.\n",
        );
        for task in params.heartbeat_additions {
            hb.push_str(&format!(
                "- **{}** (id: {}): {}\n",
                task.description, task.id, task.prompt
            ));
        }
        append_section(&mut out, &hb);
    }

    let mut remaining = match variant {
        SystemPromptVariant::ChatRemote => REMOTE_MEMORY_BUDGET_CHARS,
        SystemPromptVariant::ChatLocal => LOCAL_MEMORY_BUDGET_CHARS,
    };
    remaining = append_memory_category(&mut out, "Your Memories", params.general_memories, false, remaining);
    remaining = append_memory_category(&mut out, "User Preferences", params.preference_memories, false, remaining);
    remaining = append_memory_category(&mut out, "Learnings", params.learning_memories, true, remaining);
    let _ = append_memory_category(
        &mut out,
        "Known Issues & Resolutions",
        params.error_memories,
        false,
        remaining,
    );

    if params.has_tools {
        if let Some(catalog) = params.tool_catalog_section {
            append_section(&mut out, catalog);
        }
        if let Some(loaded) = params.loaded_tools_section {
            append_section(&mut out, loaded);
        }
    }

    if params.dynamic_ui {
        if let Some(issues) = params.last_ui_issues.as_deref()
            && !issues.trim().is_empty()
        {
            append_section(
                &mut out,
                &format!(
                    "## UI Issues In Your Last Layout\n\
Parts of the gestu-ui you produced did not render as intended:\n\
{}\n\
Fix these in your next layout, and do not repeat them.",
                    issues.trim()
                ),
            );
        }
        if let Some(report) = params.last_widget_report.as_deref()
            && !report.trim().is_empty()
        {
            append_section(
                &mut out,
                &format!(
                    "## Live Widget Report For Your Last Answer\n\
Your last live widget did not run as you wrote it:\n\
{}\n\
Fix these in your next widget, and do not repeat them.",
                    report.trim()
                ),
            );
        }
    }

    if let Some(notes) = params.pinned_notes
        && !notes.trim().is_empty()
    {
        append_section(&mut out, &format!("## Pinned Notes\n{}", notes.trim()));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_local_prompt_discourages_web_loops_teaches_choice_cards_and_stays_compact() {
        let local = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatLocal),
            soul: "You are Gestu, a concise personal assistant.",
            has_tools: true,
            dynamic_ui: true,
            vector_art: true,
            ..Default::default()
        });

        // Direct-answer / no-unnecessary-web-search rule.
        assert!(local.contains("Only call `web_search` or `web_fetch` when the user asks for live, current, or time-sensitive facts"));
        assert!(local.contains("answer DIRECTLY from your knowledge — do NOT call web tools"));
        assert!(local.contains("NEVER call file, web, memory, or tool-search tools to look up Gestu UI/card/widget"));
        assert!(local.contains("For arithmetic use the `calculate` tool"));
        assert!(local.contains("NEVER call `execute_shell_command`, PowerShell, or Python"));
        assert!(local.contains("no tools, Python or PowerShell needed"));

        // Choice-card trigger + valid 1-shot JSON example.
        assert!(local.contains("reply directly with a brief intro line followed by a `gestu-ui` choice card"));
        assert!(local.contains("```gestu-ui"));
        assert!(local.contains("\"type\":\"choice\""));
        assert!(local.contains("Choose a hike"));

        // Stays compact compared to ChatRemote.
        let remote = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: "You are Gestu, a concise personal assistant.",
            has_tools: true,
            dynamic_ui: true,
            vector_art: true,
            ..Default::default()
        });
        assert!(
            local.len() < 4_000,
            "ChatLocal system prompt should stay compact, got {} bytes",
            local.len()
        );
        assert!(
            local.len() * 3 < remote.len(),
            "ChatLocal ({} B) should be substantially smaller than ChatRemote ({} B)",
            local.len(),
            remote.len()
        );
    }
}
