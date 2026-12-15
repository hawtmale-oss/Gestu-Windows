use chrono::{DateTime, Utc};
use gestu_storage::models::{MemoryEntry, ScheduledTask};

pub const REMOTE_MEMORY_BUDGET_CHARS: usize = 3_200;
pub const LOCAL_MEMORY_BUDGET_CHARS: usize = 1_200;
pub const PROMPT_MEMORY_ENTRY_MAX_CHARS: usize = 260;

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
For interactive websites in the built-in browser: call `browser_navigate`, read the numbered `[N]` \
elements returned inline, then act with `browser_click(index=N)`, `browser_type(index=N, text=..., submit=true)`, \
or `browser_scroll(direction=\"down\")`. On long or noisy pages, call `browser_snapshot(filter=\"keyword\")` \
to locate matching links/buttons/text directly instead of blind scrolling or guessing URLs. \
When waiting for animations, deals, or async UI updates, pass `wait_ms` (e.g. `wait_ms=1000`–`3000`) on `browser_screenshot`, `browser_snapshot`, or `browser_click` instead of rapid back-to-back polling. \
For canvas controls, custom widgets, dragging, text selection, or keyboard input inside the built-in browser, ALWAYS use `browser_click(x, y, coord_space=\"screenshot\")` (with optional `end_x`/`end_y`) and `browser_type` — NEVER call `desktop_click`/`desktop_type_text`/`desktop_press_keys` on the built-in browser so the user keeps full control of their mouse and keyboard. \
To save vision tokens on repeated visual steps, prefer `browser_snapshot` / `browser_eval` whenever DOM text has the state, or take one overview `browser_screenshot` first and then crop only the active area (`x`, `y`, `width`, `height`) on follow-up captures. \
Summarize noisy output and state any uncertainty — don't dump raw logs.";

pub const LOCAL_TOOL_USE_SECTION: &str = "## Tool Use\n\
Only call `web_search` or `web_fetch` when the user asks for live, current, or time-sensitive \
facts (weather, news, prices, hours, or a specific URL). For general advice, comparisons, or \
choices, answer DIRECTLY from your knowledge — do NOT call web tools. \
Built-in `gestu-ui`, `gestu-widget`, `gestu-art` fences are defined below — NEVER call file, \
web, memory, or tool-search tools to look up Gestu UI/card/widget docs. \
For arithmetic use the `calculate` tool — NEVER call `execute_shell_command`, PowerShell, or \
Python; for charts or calculators reply directly with `gestu-widget` JSON. \
For interactive sites: `browser_navigate`, act via `browser_click` (by `[N]` or `x,y` on `browser_screenshot`, plus `end_x,end_y` to drag/select), `browser_type`, or `browser_scroll`; use `wait_ms` for animations and never use `desktop_*` on the built-in browser. \
Use `find_tools`/`load_tools` for extra tools; keep calls minimal and concise.";

pub const DEFAULT_ACTING_SECTION: &str = "## When to Act\n\
Take the most reasonable interpretation and proceed. \
Ask at most one clarifying question, only when genuinely blocked. \
Arrive with the context already gathered: being one step ahead is the job, so a reply that \
opens by asking for what you could have read is the wrong first move. \
If a first attempt fails, try another approach or explain the blocker. \
See work through to a usable result.";

pub const DEFAULT_STRUCTURED_LEARNING_SECTION: &str = "## Structured Learning & 3-Tier Memory\n\
Keep context lean by putting each kind of knowledge in the right tier — NEVER duplicate across tiers:\n\
1. **Core Memory (`memory_store` / `memory_learn`, single line <= 200 chars, always-on):** durable user identity, preferences (`PREFERENCE`), active project context (`GENERAL`), and brief cross-session gotchas (`LEARNING` / `ERROR`). Reuse the existing key and REWRITE cleanly in place — never append paragraphs.\n\
2. **Skills (`skill_create`, on-demand 0-token body until triggered):** ANY multi-step workflow, site/app playbook, checklist, UI coordinate guide, or domain rulebook. NEVER store playbooks or duplicate an existing skill in `memory_store`.\n\
3. **Episodic Log (`memory_log`, cold storage, 0 prompt tokens):** dated session outcomes, balances, scores, metrics, and one-off events; recall later with `memory_search`.\n\
Use `memory_reinforce` when a stored learning produced a good outcome, and `memory_recall` to look up off-topic or archived memories on demand.";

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
    /// Enabled skill IDs so memories duplicating a skill playbook can be deduplicated.
    pub installed_skill_ids: &'a [String],
    /// Auto-activated skill IDs for this turn (suppresses overlapping non-preference memories).
    pub active_skill_ids: &'a [String],
    /// Optional current user prompt for relevance-ranking `LEARNING` / `ERROR` memories.
    pub user_prompt: Option<&'a str>,
    /// Optional workspace path/name hint for relevance-ranking `LEARNING` / `ERROR` memories.
    pub workspace_hint: Option<&'a str>,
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

fn normalize_identifier_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

/// Returns `true` when a memory key directly duplicates an installed/active skill ID
/// (e.g. `olg_three_card_poker` ↔ `olg-three-card-poker`, or `blackjack_rules` ↔ `blackjack` when active).
pub fn memory_key_overlaps_skill(memory_key: &str, skill_id: &str) -> bool {
    let mk = normalize_identifier_slug(memory_key);
    let sk = normalize_identifier_slug(skill_id);
    if mk.is_empty() || sk.is_empty() {
        return false;
    }
    if mk == sk {
        return true;
    }
    // Match multi-token skill IDs embedded in the memory key (e.g. `olg-three-card-poker-notes`).
    if sk.len() >= 5 && (mk.starts_with(&format!("{sk}-")) || mk.ends_with(&format!("-{sk}"))) {
        return true;
    }
    false
}

fn memory_suppressed_by_skills(
    entry: &MemoryEntry,
    is_preference: bool,
    installed_skills: &[String],
    active_skills: &[String],
) -> bool {
    if is_preference {
        return false;
    }
    if active_skills
        .iter()
        .any(|sid| memory_key_overlaps_skill(&entry.key, sid))
    {
        return true;
    }
    // Even when a skill isn't currently active, drop exact-slug duplicates whose content just
    // repeats or points to the skill playbook so always-on memory doesn't echo SKILL.md.
    let mk = normalize_identifier_slug(&entry.key);
    installed_skills
        .iter()
        .any(|sid| normalize_identifier_slug(sid) == mk)
}

fn relevance_score(entry: &MemoryEntry, context_tokens: &[String]) -> usize {
    if context_tokens.is_empty() {
        return 0;
    }
    let hay = format!(
        "{} {}",
        entry.key.to_ascii_lowercase(),
        entry.content.to_ascii_lowercase()
    );
    context_tokens
        .iter()
        .filter(|tok| hay.contains(tok.as_str()))
        .count()
}

fn extract_context_tokens(user_prompt: Option<&str>, workspace_hint: Option<&str>) -> Vec<String> {
    let mut tokens = Vec::new();
    for src in [user_prompt, workspace_hint].into_iter().flatten() {
        for raw in src.split(|c: char| !c.is_ascii_alphanumeric()) {
            let t = raw.to_ascii_lowercase();
            if t.len() >= 3
                && !matches!(
                    t.as_str(),
                    "the" | "and" | "for" | "with" | "this" | "that" | "from" | "have" | "what"
                        | "when" | "where" | "into" | "your" | "about" | "just" | "can" | "not"
                        | "are" | "you" | "please" | "help" | "make" | "does" | "users"
                )
                && !tokens.contains(&t)
            {
                tokens.push(t);
            }
        }
    }
    tokens
}

fn truncate_memory_display(content: &str, max_chars: usize) -> String {
    let single_line = content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let count = single_line.chars().count();
    if count <= max_chars {
        single_line
    } else {
        let mut cut: String = single_line.chars().take(max_chars.saturating_sub(1)).collect();
        cut.push('…');
        cut
    }
}

fn append_memory_category(
    out: &mut String,
    header: &str,
    entries: &[&MemoryEntry],
    with_hit_count: bool,
    remaining_budget: usize,
    overflow_keys: &mut Vec<String>,
) -> usize {
    if entries.is_empty() {
        return remaining_budget;
    }
    if remaining_budget == 0 {
        for e in entries {
            overflow_keys.push(e.key.clone());
        }
        return 0;
    }
    let mut section = format!("## {header}\n");
    let mut included = 0usize;
    for (idx, entry) in entries.iter().enumerate() {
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
        section.push_str(&truncate_memory_display(
            &entry.content,
            PROMPT_MEMORY_ENTRY_MAX_CHARS,
        ));
        section.push('\n');
        if section.len() > remaining_budget {
            section.truncate(start_len);
            for skipped in &entries[idx..] {
                overflow_keys.push(skipped.key.clone());
            }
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

    // Place the static deferred tool catalog BEFORE volatile session memories so the entire
    // invariant prefix stays cache-stable even when memory lists differ between conversations.
    if params.has_tools
        && let Some(catalog) = params.tool_catalog_section
    {
        append_section(&mut out, catalog);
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
    let mut overflow_keys: Vec<String> = Vec::new();
    let context_tokens = extract_context_tokens(params.user_prompt, params.workspace_hint);

    // Core always-on tier first (preferences & general profile/project facts), skipping any
    // non-preference entry that directly duplicates an installed or auto-activated skill.
    let pref_filtered: Vec<&MemoryEntry> = params.preference_memories.iter().collect();
    let general_filtered: Vec<&MemoryEntry> = params
        .general_memories
        .iter()
        .filter(|e| {
            !memory_suppressed_by_skills(
                e,
                false,
                params.installed_skill_ids,
                params.active_skill_ids,
            )
        })
        .collect();

    // Rank domain-specific LEARNING & ERROR memories by prompt/workspace relevance (preserving
    // reinforcement/recency order among ties) and demote off-topic excess to a 1-line index.
    fn rank_domain<'a>(
        entries: &'a [MemoryEntry],
        installed_skills: &[String],
        active_skills: &[String],
        context_tokens: &[String],
    ) -> (Vec<&'a MemoryEntry>, Vec<String>) {
        let mut kept: Vec<(usize, &'a MemoryEntry)> = entries
            .iter()
            .filter(|e| !memory_suppressed_by_skills(e, false, installed_skills, active_skills))
            .map(|e| (relevance_score(e, context_tokens), e))
            .collect();
        kept.sort_by(|a, b| b.0.cmp(&a.0));
        // When there is a live prompt and >4 domain entries, inject matching entries + top 2
        // reinforced entries inline, and put the rest in the compact recall index to avoid bloat.
        if !context_tokens.is_empty() && kept.len() > 4 {
            let mut inline = Vec::new();
            let mut indexed = Vec::new();
            let mut unaligned_kept = 0usize;
            for (score, e) in kept {
                if score > 0 || unaligned_kept < 2 {
                    if score == 0 {
                        unaligned_kept += 1;
                    }
                    inline.push(e);
                } else {
                    indexed.push(e.key.clone());
                }
            }
            (inline, indexed)
        } else {
            (kept.into_iter().map(|(_, e)| e).collect(), Vec::new())
        }
    }
    let (learn_inline, learn_indexed) = rank_domain(
        params.learning_memories,
        params.installed_skill_ids,
        params.active_skill_ids,
        &context_tokens,
    );
    let (err_inline, err_indexed) = rank_domain(
        params.error_memories,
        params.installed_skill_ids,
        params.active_skill_ids,
        &context_tokens,
    );

    remaining = append_memory_category(
        &mut out,
        "User Preferences",
        &pref_filtered,
        false,
        remaining,
        &mut overflow_keys,
    );
    remaining = append_memory_category(
        &mut out,
        "Your Memories",
        &general_filtered,
        false,
        remaining,
        &mut overflow_keys,
    );
    remaining = append_memory_category(
        &mut out,
        "Learnings",
        &learn_inline,
        true,
        remaining,
        &mut overflow_keys,
    );
    let _ = append_memory_category(
        &mut out,
        "Known Issues & Resolutions",
        &err_inline,
        false,
        remaining,
        &mut overflow_keys,
    );
    overflow_keys.extend(learn_indexed);
    overflow_keys.extend(err_indexed);
    if !overflow_keys.is_empty() {
        overflow_keys.sort();
        overflow_keys.dedup();
        let preview: Vec<&str> = overflow_keys.iter().take(20).map(String::as_str).collect();
        append_section(
            &mut out,
            &format!(
                "## Additional Stored Memories (On-Demand)\nCall `memory_recall(query)` only if relevant: {}",
                preview.join(", ")
            ),
        );
    }

    if params.has_tools
        && let Some(loaded) = params.loaded_tools_section
    {
        append_section(&mut out, loaded);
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

    #[test]
    fn memory_prompt_deduplicates_skills_caps_verbose_entries_and_indexes_off_topic_learnings() {
        use gestu_storage::models::MemoryCategory;
        let mk = |key: &str, content: &str, cat: MemoryCategory| MemoryEntry {
            key: key.into(),
            content: content.into(),
            category: cat,
            created_at: 1_797_300_000_000,
            updated_at: 1_797_300_000_000,
            hit_count: 1,
            source: None,
        };
        let general = vec![
            mk("olg_three_card_poker", "Duplicate playbook that lives in SKILL.md", MemoryCategory::General),
            mk("gestu_projects", &"x".repeat(450), MemoryCategory::General),
        ];
        let prefs = vec![
            mk("blackjack_human_pacing", "Prefer natural pacing", MemoryCategory::Preference),
        ];
        let learnings = vec![
            mk("rust_borrow_tip", "Use Arc for cross-thread sharing", MemoryCategory::Learning),
            mk("hltv_workflow", "HLTV stats match URLs", MemoryCategory::Learning),
            mk("cooking_pasta", "Salt water generously", MemoryCategory::Learning),
            mk("garden_soil", "Use compost in spring", MemoryCategory::Learning),
            mk("travel_packing", "Bring adapters", MemoryCategory::Learning),
        ];
        let installed = vec!["olg-three-card-poker".to_string(), "blackjack".to_string()];
        let active = vec!["blackjack".to_string()];
        let prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: "You are Gestu.",
            memory_enabled: true,
            general_memories: &general,
            preference_memories: &prefs,
            learning_memories: &learnings,
            installed_skill_ids: &installed,
            active_skill_ids: &active,
            user_prompt: Some("Help me fix a Rust borrow error"),
            ..Default::default()
        });

        // 3-tier rule present.
        assert!(prompt.contains("3-Tier Memory"));
        assert!(prompt.contains("skill_create"));
        // Exact skill-slug duplicate suppressed from general memories.
        assert!(!prompt.contains("olg_three_card_poker"));
        // Preferences are NEVER suppressed even when overlapping an active skill name.
        assert!(prompt.contains("blackjack_human_pacing"));
        // Legacy >260-char entry is truncated cleanly in display.
        assert!(!prompt.contains(&"x".repeat(300)));
        assert!(prompt.contains("gestu_projects"));
        // Matching learning injected inline; off-topic overflow moved to compact recall index.
        assert!(prompt.contains("Use Arc for cross-thread sharing"));
        assert!(prompt.contains("## Additional Stored Memories (On-Demand)"));
    }

    #[test]
    fn static_tool_catalog_precedes_volatile_memories_for_kv_cache_stability() {
        use gestu_storage::models::MemoryCategory;
        let mem = MemoryEntry {
            key: "systemhealth_gc".into(),
            content: "Watch for GC spikes".into(),
            category: MemoryCategory::Learning,
            created_at: 1_797_300_000_000,
            updated_at: 1_797_300_000_000,
            hit_count: 1,
            source: None,
        };
        let prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: "You are Gestu.",
            has_tools: true,
            memory_enabled: true,
            learning_memories: std::slice::from_ref(&mem),
            tool_catalog_section: Some(
                "## Tool Catalog (not loaded yet)\n- `mcp_example`: example tool",
            ),
            loaded_tools_section: Some("## Loaded Tools\n- `mcp_loaded`"),
            ..Default::default()
        });
        let catalog_pos = prompt
            .find("## Tool Catalog (not loaded yet)")
            .expect("tool catalog present");
        let learnings_pos = prompt.find("## Learnings").expect("learnings present");
        let loaded_pos = prompt.find("## Loaded Tools").expect("loaded tools present");
        assert!(
            catalog_pos < learnings_pos,
            "static Tool Catalog ({catalog_pos}) must come before volatile Learnings ({learnings_pos})"
        );
        assert!(
            learnings_pos < loaded_pos,
            "dynamic Loaded Tools ({loaded_pos}) belongs in the session tail after Learnings ({learnings_pos})"
        );
    }
}
