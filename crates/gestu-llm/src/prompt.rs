use gestu_storage::models::{MemoryEntry, ScheduledTask};

pub const REMOTE_MEMORY_BUDGET_CHARS: usize = 48_000;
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
When calling a tool, include a short `summary` in plain layman English explaining what the call does for the user. \
Summarize noisy output and state any uncertainty — don't dump raw logs.";

pub const DEFAULT_ACTING_SECTION: &str = "## When to Act\n\
Take the most reasonable interpretation and proceed. \
Ask at most one clarifying question, only when genuinely blocked. \
Arrive with the context already gathered: being one step ahead is the job, so a reply that \
opens by asking for what you could have read is the wrong first move. \
If a first attempt fails, try another approach or explain the blocker. \
See work through to a usable result.";

pub const DEFAULT_STRUCTURED_LEARNING_SECTION: &str = "## Structured Learning\n\
Use memory_learn to record categorized learnings:\n\
- Record user corrections and preferences as PREFERENCE entries\n\
- Record things that worked well as LEARNING entries\n\
- Record error resolutions as ERROR entries\n\
If the fact is already stored in the sections below, reuse its existing key so it is updated \
in place rather than duplicated.\n\
Use memory_reinforce when a stored learning produced a good outcome.";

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
        section.push_str("- **");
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
        append_section(&mut out, DEFAULT_TOOL_USE_SECTION);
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
    // Interactive cards and drawn art (Android's Dynamic UI + Vector Art sections). Part of the
    // invariant prefix, so they cost nothing per turn once cached.
    if variant == SystemPromptVariant::ChatRemote && params.dynamic_ui {
        append_section(&mut out, &crate::prompt_ui::dynamic_ui_section(params.vector_art));
        append_section(&mut out, &crate::prompt_ui::live_widget_section());
        if params.vector_art {
            append_section(&mut out, &crate::prompt_ui::vector_art_section());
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

    if let Some(notes) = params.pinned_notes
        && !notes.trim().is_empty()
    {
        append_section(&mut out, &format!("## Pinned Notes\n{}", notes.trim()));
    }

    out
}
