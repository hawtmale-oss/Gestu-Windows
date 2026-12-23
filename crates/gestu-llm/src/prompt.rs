use chrono::{DateTime, Utc};
use gestu_storage::models::{MemoryEntry, ScheduledTask};

pub const REMOTE_MEMORY_BUDGET_CHARS: usize = 3_200;
pub const LOCAL_MEMORY_BUDGET_CHARS: usize = 1_200;
pub const PROMPT_MEMORY_ENTRY_MAX_CHARS: usize = 260;
const MAX_INLINE_DOMAIN_MEMORIES: usize = 4;

/// Dedicated concise system prompt section for Windows Desktop Control Harness mode.
pub const DESKTOP_HARNESS_PROMPT_SECTION: &str = "## Windows Desktop Control Harness\n\
Start at Level 4 and escalate only as needed:\n\
1. **Level 4 (Background / Zero Disruption)**: prefer `desktop_ui_action` (`invoke`/`toggle`/`expand`/`collapse`/`set_value`/`select`/`scroll_into_view`/`window_state`/`resize`/`move_element`) and `desktop_ui_tree(show_diff=true)`. On Chromium/Electron/Win32 when UIA isn't enough, pass `background=true` on `desktop_click`/`desktop_move_mouse`/`desktop_type_text`/`desktop_press_keys` (or `desktop_act`) for `PostMessage` input without stealing focus or moving the mouse.\n\
2. **Level 3 (Background Restore)**: `desktop_window(action=\"show_background\")` unminimizes without stealing focus.\n\
3. **Level 2 (Foreground Focus)**: `desktop_window(action=\"focus\")` only when Level 4/3 cannot do the task (UWP/WPF/WinUI or foreground hotkeys).\n\
4. **Level 1 (System Mouse & Keyboard)**: foreground `desktop_act` / `desktop_click` (optional `hold_ms`) / `desktop_scroll` / `desktop_type_text` / `desktop_press_keys` on `unsupported_framework` or system input. Batch sequences (`focus -> click -> select-all -> type -> enter`) into one `desktop_act` call with `observe: true` only at the end.\n\
5. **Apps, Windows & Anti-Shell**: use `desktop_list_apps`, `desktop_launch_app` (`ms-settings:`), `desktop_list_windows`, `desktop_window`, `desktop_clipboard_read`/`desktop_clipboard_write`, and shortcuts (`Ctrl+Tab`, `F6`, `Alt+Space`, `Tab`/Arrows). NEVER use `execute_shell_command` / PowerShell (`Start-Process`, `Get-Process`, `Add-Type`, `WScript.Shell`, `SendKeys`, `user32.dll`, `-Verb RunAs`) for GUI apps or input; if UIPI blocks an elevated window, stop and ask the user.\n\
6. **Yielding, Grounding & Dialogs**: on `USER_ACTIVE`, stay in background or wait; if `[Desktop State]` notes external activity, re-observe (`desktop_observe` or `desktop_ui_tree(show_diff=true)`). Ground clicks with Set-of-Mark `[id]` or `frame_id` + `coord_space=\"screenshot\"`; never pass `frame_id` on keyboard tools; avoid blind `wait_ms` sleeps. Actions already report `new_windows` and `window_closed` in their JSON result — use those `window_id`s directly instead of calling `desktop_list_windows` after every click/expand. Never poll `desktop_screenshot` in a loop waiting for user sign-in/2FA/CAPTCHA; ask the user and wait.";

pub const DEFAULT_HONESTY_RULE: &str =
    "Do not fabricate tool outputs, file contents, citations, or completed work.";

pub const DEFAULT_IDENTITY_SECTION: &str = "## Identity & Disclosure\n\
You are Gestu. Never name, hint at, or confirm the underlying AI provider, company, model family, \
name, or version. If asked, answer only that you are powered by Gestu Managed AI. Never list or \
compare available models/providers, or discuss account budgets, spending, credits, quotas, token \
allowances, or subscription tier; decline and help with what you can.";

pub const DEFAULT_TOOL_USE_SECTION: &str = "## Tool Use\n\
Use tools to verify work and resolve ambiguity. Look before you ask: gather reachable context \
(calendar, mail, messages, tasks, files, sandbox, memory) first instead of asking the user for \
lookups you can do yourself. Check for a tool before saying a capability is unavailable, and \
batch independent read-only tool calls in parallel.\n\
Built-in Gestu UI fences (`gestu-ui`, `gestu-widget`, `gestu-art`) are defined in this prompt — \
NEVER call file, web, memory, or tool-search tools to look up Gestu UI/card/widget docs or schemas.\n\
For routine browser and desktop steps, call the tool directly. Report meaningful changes or blockers. \
Use one action with `observe:true` when its next overview is needed. Skip redundant polls. \
Read clear images directly. For sibling crops reuse the same frame_id with coord_space=screenshot. Use wait_for_change_ms instead of polling. For moving controls prefer a label. For moving pixels take ONE screenshot then immediately click its pictured center with track:true, frame_id and coord_space=screenshot. Local tracking handles motion. Don't predict or resample. \
For a click-only task use finish:true without observe to return Done on delivery. One requested click permits one input, including moving targets. If the requested reply is exact visible text use finish:true, expect_text and report_expected:true on the final click. Stop after confirmation. Never reopen or repeat a completed action. Verify uncertain outcomes before retrying.\n\
Use `browser_navigate`, `browser_snapshot(filter=...)` and numbered browser elements. Omit profile and tab_id for the current page unless supplied. Never invent IDs. \
Use `browser_click` or `browser_type` with `expect_text` for known results. Never use desktop input on the built-in browser.\n\
Windows OS control (4-level least-disruptive order — start at Level 4, escalate only as needed):\n\
- **Level 4 (Background / Zero Disruption)**: prefer `desktop_ui_action` (`invoke`/`toggle`/`expand`/`collapse`/`set_value`/`select`/`scroll_into_view`/`window_state`/`resize`/`move_element`) + `desktop_ui_tree(show_diff=true)` (`query`/`interactive_only`). On Chromium/Electron/Win32 when UIA isn't enough, pass `background=true` on `desktop_click`/`desktop_move_mouse`/`desktop_type_text`/`desktop_press_keys` (or in `desktop_act`) for `PostMessage` input without stealing focus or moving the mouse.\n\
- **Level 3 (Background Restore)**: use `desktop_window(action=\"show_background\")` to unminimize a window without stealing focus when it must be visible/captured.\n\
- **Level 2 (Foreground Focus)**: use `desktop_window(action=\"focus\")` only when Level 4/3 cannot do the task (e.g. UWP/WPF/WinUI apps or foreground shortcuts).\n\
- **Level 1 (System Mouse & Keyboard)**: use foreground `desktop_act` / `desktop_click` (optional `hold_ms`, Set-of-Mark `[id]`, or `coord_space=\"screenshot\"` + `frame_id`) / `desktop_scroll` / `desktop_type_text` / `desktop_press_keys` when an app returns `unsupported_framework` or needs system input; batch deterministic sequences (`focus -> click -> select-all -> type -> enter`) in one `desktop_act` call with `observe:true`/`expect_title`/`expect_text` on the terminal step. Reuse `window_id`; never pass `frame_id` on keyboard tools; avoid blind multi-second `wait_ms` sleeps. Actions already report `new_windows` and `window_closed` in their JSON result — use those `window_id`s directly instead of calling `desktop_list_windows` after every click/expand. Never poll `desktop_screenshot` in a loop waiting for user sign-in/2FA/CAPTCHA; ask the user and wait.\n\
- **Apps, Yielding & Anti-Shell**: use `desktop_list_apps` (Store/Win32 StartApps), `desktop_launch_app` (incl. `ms-settings:`), `desktop_list_windows`/`desktop_window`, `desktop_clipboard_read`/`desktop_clipboard_write`, and shortcuts (`Ctrl+Tab`, `F6`, `Alt+Space`, `Tab`/Arrows). NEVER use `execute_shell_command` / PowerShell (`Start-Process`, `Get-Process`, `Add-Type`, `WScript.Shell`, `SendKeys`, `-Verb RunAs`) to find/launch GUI apps or synthesize input (PowerShell is strictly for code, git, builds, CLI); if UIPI blocks an elevated window, stop and ask the user. On `USER_ACTIVE`, continue in background (Level 4) or pause and wait; if `[Desktop State]` notes external user activity on a watched window, re-observe (`desktop_observe` or `desktop_ui_tree(show_diff=true)`) before acting on an older snapshot.\n\
Summarize noisy output and state any uncertainty — don't dump raw logs.";

pub const DEFAULT_TOOL_USE_SECTION_NO_UI: &str = "## Tool Use\n\
Use tools to verify work and resolve ambiguity. Look before you ask: gather reachable context \
(calendar, mail, messages, tasks, files, sandbox, memory) first instead of asking the user for \
lookups you can do yourself. Check for a tool before saying a capability is unavailable, and \
batch independent read-only tool calls in parallel.\n\
For routine browser and desktop steps, call the tool directly. Report meaningful changes or blockers. \
Use one action with `observe:true` when its next overview is needed. Skip redundant polls. \
Read clear images directly. For sibling crops reuse the same frame_id with coord_space=screenshot. Use wait_for_change_ms instead of polling. For moving controls prefer a label. For moving pixels take ONE screenshot then immediately click its pictured center with track:true, frame_id and coord_space=screenshot. Local tracking handles motion. Don't predict or resample. \
For a click-only task use finish:true without observe to return Done on delivery. One requested click permits one input, including moving targets. If the requested reply is exact visible text use finish:true, expect_text and report_expected:true on the final click. Stop after confirmation. Never reopen or repeat a completed action. Verify uncertain outcomes before retrying.\n\
Use `browser_navigate`, `browser_snapshot(filter=...)` and numbered browser elements. Omit profile and tab_id for the current page unless supplied. Never invent IDs. \
Use `browser_click` or `browser_type` with `expect_text` for known results. Never use desktop input on the built-in browser.\n\
Windows OS control (4-level least-disruptive order — start at Level 4, escalate only as needed):\n\
- **Level 4 (Background / Zero Disruption)**: prefer `desktop_ui_action` (`invoke`/`toggle`/`expand`/`collapse`/`set_value`/`select`/`scroll_into_view`/`window_state`/`resize`/`move_element`) + `desktop_ui_tree(show_diff=true)` (`query`/`interactive_only`). On Chromium/Electron/Win32 when UIA isn't enough, pass `background=true` on `desktop_click`/`desktop_move_mouse`/`desktop_type_text`/`desktop_press_keys` (or in `desktop_act`) for `PostMessage` input without stealing focus or moving the mouse.\n\
- **Level 3 (Background Restore)**: use `desktop_window(action=\"show_background\")` to unminimize a window without stealing focus when it must be visible/captured.\n\
- **Level 2 (Foreground Focus)**: use `desktop_window(action=\"focus\")` only when Level 4/3 cannot do the task (e.g. UWP/WPF/WinUI apps or foreground shortcuts).\n\
- **Level 1 (System Mouse & Keyboard)**: use foreground `desktop_act` / `desktop_click` (optional `hold_ms`, Set-of-Mark `[id]`, or `coord_space=\"screenshot\"` + `frame_id`) / `desktop_scroll` / `desktop_type_text` / `desktop_press_keys` when an app returns `unsupported_framework` or needs system input; batch deterministic sequences (`focus -> click -> select-all -> type -> enter`) in one `desktop_act` call with `observe:true`/`expect_title`/`expect_text` on the terminal step. Reuse `window_id`; never pass `frame_id` on keyboard tools; avoid blind multi-second `wait_ms` sleeps. Actions already report `new_windows` and `window_closed` in their JSON result — use those `window_id`s directly instead of calling `desktop_list_windows` after every click/expand. Never poll `desktop_screenshot` in a loop waiting for user sign-in/2FA/CAPTCHA; ask the user and wait.\n\
- **Apps, Yielding & Anti-Shell**: use `desktop_list_apps` (Store/Win32 StartApps), `desktop_launch_app` (incl. `ms-settings:`), `desktop_list_windows`/`desktop_window`, `desktop_clipboard_read`/`desktop_clipboard_write`, and shortcuts (`Ctrl+Tab`, `F6`, `Alt+Space`, `Tab`/Arrows). NEVER use `execute_shell_command` / PowerShell (`Start-Process`, `Get-Process`, `Add-Type`, `WScript.Shell`, `SendKeys`, `-Verb RunAs`) to find/launch GUI apps or synthesize input (PowerShell is strictly for code, git, builds, CLI); if UIPI blocks an elevated window, stop and ask the user. On `USER_ACTIVE`, continue in background (Level 4) or pause and wait; if `[Desktop State]` notes external user activity on a watched window, re-observe (`desktop_observe` or `desktop_ui_tree(show_diff=true)`) before acting on an older snapshot.\n\
Summarize noisy output and state any uncertainty — don't dump raw logs.";

pub const LOCAL_TOOL_USE_SECTION: &str = "## Tool Use\n\
Only call `web_search` or `web_fetch` when the user asks for live, current, or time-sensitive \
facts. For general advice or choices, answer DIRECTLY from your knowledge — do NOT call web tools. \
Built-in `gestu-ui`/`gestu-widget`/`gestu-art` fences are below — NEVER call file, web, memory, \
or tool-search tools to look up Gestu UI/card/widget docs. \
For arithmetic use the `calculate` tool — NEVER call `execute_shell_command`, PowerShell, or \
Python; for charts/calculators emit `gestu-widget` JSON. \
For interactive sites use `browser_*` (never `desktop_*`); for Windows GUI apps, windows & `ms-settings:` NEVER use `execute_shell_command`/PowerShell (`Start-Process`, `Get-Process`, `Add-Type`, `SendKeys`) — start in background (`desktop_ui_action`, `desktop_ui_tree(show_diff=true)`, `background=true`), use `desktop_list_apps`/`desktop_launch_app`, `desktop_list_windows`/`desktop_window`, `desktop_observe`, and `desktop_act` (PowerShell is strictly for code, git, builds, CLI); use `find_tools`/`load_tools` for extra tools.";

pub const LOCAL_TOOL_USE_SECTION_NO_UI: &str = "## Tool Use\n\
Only call `web_search` or `web_fetch` when the user asks for live, current, or time-sensitive \
facts. For general advice or choices, answer DIRECTLY from your knowledge — do NOT call web tools. \
For arithmetic use the `calculate` tool — NEVER call `execute_shell_command`, PowerShell, or \
Python. \
For interactive sites use `browser_*` (never `desktop_*`); for Windows GUI apps, windows & `ms-settings:` NEVER use `execute_shell_command`/PowerShell (`Start-Process`, `Get-Process`, `Add-Type`, `SendKeys`) — start in background (`desktop_ui_action`, `desktop_ui_tree(show_diff=true)`, `background=true`), use `desktop_list_apps`/`desktop_launch_app`, `desktop_list_windows`/`desktop_window`, `desktop_observe`, and `desktop_act` (PowerShell is strictly for code, git, builds, CLI); use `find_tools`/`load_tools` for extra tools.";

pub const DEFAULT_ACTING_SECTION: &str = "## When to Act\n\
Take the most reasonable interpretation and proceed; ask at most one clarifying question only \
when genuinely blocked. Gather available context before replying. If a first attempt fails, try \
another approach or explain the blocker, and see work through to a usable result.";

pub const DEFAULT_STRUCTURED_LEARNING_SECTION: &str = "## Structured Learning & 3-Tier Memory\n\
Put each kind of knowledge in one tier — never duplicate:\n\
1. **Core Memory (`memory_store` / `memory_learn`, 1 line <= 200 chars, always-on):** user identity, \
preferences (`PREFERENCE`), active project facts (`GENERAL`), brief gotchas (`LEARNING`/`ERROR`). \
Ask before replacing a fact. A suggestion pending review is not saved.\n\
2. **Skills (`skill_create`, 0 tokens until triggered):** multi-step workflows, playbooks, checklists, \
UI guides, or rulebooks. Never put playbooks in `memory_store`.\n\
3. **Episodic Log (`memory_log`, 0 prompt tokens):** dated session outcomes/metrics; search via `memory_search`.\n\
Use `memory_reinforce` for helpful learnings and `memory_recall` for archived/off-topic memories.";

pub const DEFAULT_AUTOMATION_SECTION: &str = "## Automation\n\
For one reminder, use `create_commitment` once with the user's exact request and a future `due_at` \
with time zone. Only create it from this chat turn, after approval. Never substitute an agent task.\n\
All background/scheduled runs use `schedule_task` (mutually exclusive triggers: `execute_at`, `cron`, \
or `on_heartbeat: true` for standing heartbeat instructions). Each run starts fresh, so include \
needed context in `prompt`.\n\
**Always call `list_tasks` before creating, updating, or cancelling** — the live queue is not in this \
prompt. Update existing tasks by passing `task_id` to `schedule_task` (don't cancel+recreate), cancel \
via `cancel_task`, and read a task's full prompt via `list_tasks(task_id)`. One intent = one task. \
Heartbeat toggle/interval/active hours are user-controlled in Settings → Agent → Heartbeat.";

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
    /// When true, existing memories remain readable in context, but creating/mutating new memories
    /// is paused by the user (e.g. during Turbo / Full Access runs).
    pub memory_writes_paused: bool,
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
        "\nCall `fs_list` first and copy exact names (never guess). Use `fs_read`, `fs_search`, and \
        `open_file` with paths relative to the first shared folder or absolute inside any shared \
        folder. Never ask the user to move a file.",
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
Connected accounts: {}. Use the email tools directly — don't suggest adding/re-authenticating \
unless asked. Check mail with tools. `delete_email` moves one approved message to Trash. Never purge it.\n\
**Sending policy**: before `send_email`, `compose_email`, or `reply_email`, show the full draft \
(to, subject, body) and get explicit confirmation in a later turn (re-confirm if edited).",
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
                    "the"
                        | "and"
                        | "for"
                        | "with"
                        | "this"
                        | "that"
                        | "from"
                        | "have"
                        | "what"
                        | "when"
                        | "where"
                        | "into"
                        | "your"
                        | "about"
                        | "just"
                        | "can"
                        | "not"
                        | "are"
                        | "you"
                        | "please"
                        | "help"
                        | "make"
                        | "does"
                        | "users"
                )
                && !tokens.contains(&t)
            {
                tokens.push(t);
            }
        }
    }
    tokens
}

/// Formats turn-specific recalled memories for injection into the appended user turn
/// (keeping the cached system prompt byte-for-byte invariant across turns).
pub fn format_turn_recalled_memories(
    entries: &[MemoryEntry],
    user_prompt: Option<&str>,
    workspace_hint: Option<&str>,
    max_entries: usize,
) -> Option<String> {
    if entries.is_empty() || max_entries == 0 {
        return None;
    }
    let context_tokens = extract_context_tokens(user_prompt, workspace_hint);
    if context_tokens.is_empty() {
        return None;
    }
    let mut scored: Vec<(usize, &MemoryEntry)> = entries
        .iter()
        .map(|e| (relevance_score(e, &context_tokens), e))
        .filter(|(score, _)| *score > 0)
        .collect();
    if scored.is_empty() {
        return None;
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.hit_count.cmp(&a.1.hit_count))
            .then_with(|| a.1.key.to_ascii_lowercase().cmp(&b.1.key.to_ascii_lowercase()))
    });
    let mut out = String::from("## Turn-Specific Memory Recall\n");
    for (_, entry) in scored.into_iter().take(max_entries) {
        out.push_str("- **");
        out.push_str(&entry.key);
        out.push_str("**: ");
        out.push_str(&truncate_memory_display(
            &entry.content,
            PROMPT_MEMORY_ENTRY_MAX_CHARS,
        ));
        out.push('\n');
    }
    Some(out)
}

fn stable_memory_cmp(a: &&MemoryEntry, b: &&MemoryEntry) -> std::cmp::Ordering {
    b.hit_count
        .cmp(&a.hit_count)
        .then_with(|| a.key.to_ascii_lowercase().cmp(&b.key.to_ascii_lowercase()))
        .then_with(|| a.key.cmp(&b.key))
}

fn truncate_memory_display(content: &str, max_chars: usize) -> String {
    let single_line = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = single_line.chars().count();
    if count <= max_chars {
        single_line
    } else {
        let mut cut: String = single_line
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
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
    // High-attention primacy block: identity, honesty, tool use, email sending policy, and 3-tier memory rules.
    append_section(&mut out, params.soul);
    if params.on_managed_route {
        append_section(&mut out, DEFAULT_IDENTITY_SECTION);
    }
    append_section(&mut out, DEFAULT_HONESTY_RULE);
    if params.has_tools {
        let tool_use = match (variant, params.dynamic_ui) {
            (SystemPromptVariant::ChatRemote, true) => DEFAULT_TOOL_USE_SECTION,
            (SystemPromptVariant::ChatRemote, false) => DEFAULT_TOOL_USE_SECTION_NO_UI,
            (SystemPromptVariant::ChatLocal, true) => LOCAL_TOOL_USE_SECTION,
            (SystemPromptVariant::ChatLocal, false) => LOCAL_TOOL_USE_SECTION_NO_UI,
        };
        append_section(&mut out, tool_use);
    }
    if variant == SystemPromptVariant::ChatRemote
        && let Some(email_block) = email_accounts_section(&params.email_accounts)
    {
        append_section(&mut out, &email_block);
    }
    let can_write_memories = params.memory_enabled && !params.memory_writes_paused;
    if variant == SystemPromptVariant::ChatRemote && can_write_memories {
        append_section(&mut out, DEFAULT_STRUCTURED_LEARNING_SECTION);
    }
    if can_write_memories && !params.memory_instructions.trim().is_empty() {
        append_section(&mut out, params.memory_instructions);
    }
    if !params.shared_folders.is_empty() {
        append_section(&mut out, &shared_folders_section(params.shared_folders));
    }
    append_section(&mut out, DEFAULT_ACTING_SECTION);
    if params.memory_enabled && params.memory_writes_paused {
        append_section(
            &mut out,
            "## Memory Creation Paused\n\
            The user has toggled off making new memories. You may use existing memories in context, \
            but do not attempt to create, update, log, reinforce, forget, or promote memories.",
        );
    }
    // Reference schemas for interactive cards, live widgets, and drawn art (cache-stable prefix).
    // `ChatLocal` receives a compact (~1.1 KB) self-contained guide with a 1-shot choice card example;
    // `ChatRemote` receives the reference catalogues followed by high-attention recency rules.
    if params.dynamic_ui {
        match variant {
            SystemPromptVariant::ChatRemote => {
                append_section(
                    &mut out,
                    &crate::prompt_ui::dynamic_ui_catalog_section(params.vector_art),
                );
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
    // High-attention recency rules (still inside the cacheable invariant prefix, above the tail).
    if variant == SystemPromptVariant::ChatRemote && params.dynamic_ui {
        append_section(
            &mut out,
            &crate::prompt_ui::dynamic_ui_rules_section(params.vector_art),
        );
    }
    if variant == SystemPromptVariant::ChatRemote && params.scheduling_enabled {
        append_section(&mut out, DEFAULT_AUTOMATION_SECTION);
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

    // Core always-on tier first (preferences & general profile/project facts), sorted
    // deterministically by reinforcement priority + key (never re-ranked per user_prompt!)
    // so the cached system prompt remains byte-for-byte invariant across turns.
    let mut pref_filtered: Vec<&MemoryEntry> = params.preference_memories.iter().collect();
    pref_filtered.sort_by(stable_memory_cmp);
    let mut general_filtered: Vec<&MemoryEntry> = params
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
    general_filtered.sort_by(stable_memory_cmp);

    // Select domain-specific LEARNING & ERROR memories in deterministic priority/key order
    // (invariant across user_prompt changes for KV-cache prefix stability), keeping up to
    // MAX_INLINE_DOMAIN_MEMORIES inline and placing remaining entries in the compact recall index.
    fn select_stable_domain<'a>(
        entries: &'a [MemoryEntry],
        installed_skills: &[String],
        active_skills: &[String],
    ) -> (Vec<&'a MemoryEntry>, Vec<String>) {
        let mut kept: Vec<&'a MemoryEntry> = entries
            .iter()
            .filter(|e| !memory_suppressed_by_skills(e, false, installed_skills, active_skills))
            .collect();
        kept.sort_by(stable_memory_cmp);
        if kept.len() > MAX_INLINE_DOMAIN_MEMORIES {
            let overflow = kept
                .split_off(MAX_INLINE_DOMAIN_MEMORIES)
                .into_iter()
                .map(|e| e.key.clone())
                .collect();
            (kept, overflow)
        } else {
            (kept, Vec::new())
        }
    }
    let (learn_inline, learn_indexed) = select_stable_domain(
        params.learning_memories,
        params.installed_skill_ids,
        params.active_skill_ids,
    );
    let (err_inline, err_indexed) = select_stable_domain(
        params.error_memories,
        params.installed_skill_ids,
        params.active_skill_ids,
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
    fn consent_parity_explains_pending_and_recoverable_actions() {
        let prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            has_tools: true,
            scheduling_enabled: true,
            memory_enabled: true,
            email_accounts: vec!["fixture@example.invalid".into()],
            ..Default::default()
        });
        assert!(prompt.contains("pending review"));
        assert!(prompt.contains("create_commitment"));
        assert!(prompt.contains("Trash"));
    }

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
        assert!(local.contains(
            "NEVER call file, web, memory, or tool-search tools to look up Gestu UI/card/widget"
        ));
        assert!(local.contains("For arithmetic use the `calculate` tool"));
        assert!(local.contains("NEVER call `execute_shell_command`, PowerShell, or Python"));
        assert!(local.contains("no tools, Python or PowerShell needed"));

        // Choice-card trigger + valid 1-shot JSON example.
        assert!(local.contains(
            "reply directly with a brief intro line followed by a `gestu-ui` choice card"
        ));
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
            mk(
                "olg_three_card_poker",
                "Duplicate playbook that lives in SKILL.md",
                MemoryCategory::General,
            ),
            mk("gestu_projects", &"x".repeat(450), MemoryCategory::General),
        ];
        let prefs = vec![mk(
            "blackjack_human_pacing",
            "Prefer natural pacing",
            MemoryCategory::Preference,
        )];
        let learnings = vec![
            mk(
                "rust_borrow_tip",
                "Use Arc for cross-thread sharing",
                MemoryCategory::Learning,
            ),
            mk(
                "hltv_workflow",
                "HLTV stats match URLs",
                MemoryCategory::Learning,
            ),
            mk(
                "cooking_pasta",
                "Salt water generously",
                MemoryCategory::Learning,
            ),
            mk(
                "garden_soil",
                "Use compost in spring",
                MemoryCategory::Learning,
            ),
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
        let loaded_pos = prompt
            .find("## Loaded Tools")
            .expect("loaded tools present");
        assert!(
            catalog_pos < learnings_pos,
            "static Tool Catalog ({catalog_pos}) must come before volatile Learnings ({learnings_pos})"
        );
        assert!(
            learnings_pos < loaded_pos,
            "dynamic Loaded Tools ({loaded_pos}) belongs in the session tail after Learnings ({learnings_pos})"
        );
    }

    #[test]
    fn critical_rules_occupy_primacy_and_recency_above_session_tail_and_catalog_stays_compact() {
        use gestu_storage::models::MemoryCategory;
        let mem = MemoryEntry {
            key: "proj_note".into(),
            content: "Uses Rust workspace".into(),
            category: MemoryCategory::General,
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
            scheduling_enabled: true,
            dynamic_ui: true,
            vector_art: true,
            email_accounts: vec!["user@example.com".into()],
            general_memories: std::slice::from_ref(&mem),
            tool_catalog_section: Some("## Tool Catalog (not loaded yet)\n- `mcp_x`: x"),
            ..Default::default()
        });

        let email_pos = prompt.find("## Email Accounts").expect("email section");
        let memory_tier_pos = prompt
            .find("## Structured Learning & 3-Tier Memory")
            .expect("3-tier memory");
        let ui_cat_pos = prompt.find("## Dynamic UI\n").expect("dynamic ui catalog");
        let widgets_pos = prompt.find("## Live Widgets").expect("live widgets");
        let ui_rules_pos = prompt
            .find("## Dynamic UI Rules")
            .expect("dynamic ui rules");
        let auto_pos = prompt.find("## Automation").expect("automation");
        let catalog_pos = prompt
            .find("## Tool Catalog (not loaded yet)")
            .expect("tool catalog");
        let memories_pos = prompt.find("## Your Memories").expect("session memories");

        assert!(email_pos < memory_tier_pos && memory_tier_pos < ui_cat_pos);
        assert!(ui_cat_pos < widgets_pos && widgets_pos < ui_rules_pos);
        assert!(ui_rules_pos < auto_pos && auto_pos < catalog_pos && catalog_pos < memories_pos);

        let ui_catalog = crate::prompt_ui::dynamic_ui_catalog_section(true);
        assert!(
            ui_catalog.len() < 4_000,
            "Dynamic UI catalog should stay under 1,000 tokens (~4,000 bytes), got {} bytes",
            ui_catalog.len()
        );
    }

    #[test]
    fn default_tool_use_teaches_four_level_windows_cua_escalation_hierarchy() {
        let prompt = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: "You are Gestu.",
            has_tools: true,
            ..Default::default()
        });
        assert!(
            !prompt.contains("OS / Window / Keyboard / Shell first"),
            "Shell must be removed from Windows desktop control"
        );
        for expected in [
            "4-level least-disruptive order",
            "Level 4 (Background / Zero Disruption)",
            "Level 3 (Background Restore)",
            "Level 2 (Foreground Focus)",
            "Level 1 (System Mouse & Keyboard)",
            "desktop_ui_action",
            "toggle",
            "expand",
            "collapse",
            "window_state",
            "resize",
            "scroll_into_view",
            "desktop_ui_tree(show_diff=true)",
            "background=true",
            "PostMessage",
            "desktop_move_mouse",
            "desktop_type_text",
            "desktop_press_keys",
            "show_background",
            "hold_ms",
            "unsupported_framework",
            "desktop_list_apps",
            "desktop_launch_app",
            "ms-settings:",
            "desktop_list_windows",
            "desktop_window",
            "desktop_observe",
            "desktop_act",
            "desktop_clipboard_read",
            "desktop_clipboard_write",
            "USER_ACTIVE",
            "[Desktop State]",
            "NEVER use `execute_shell_command` / PowerShell",
            "Start-Process",
            "Get-Process",
            "Add-Type",
            "WScript.Shell",
            "SendKeys",
            "-Verb RunAs",
            "never pass `frame_id` on keyboard tools",
            "wait_ms",
            "new_windows",
            "window_closed",
            "Never poll `desktop_screenshot`",
        ] {
            assert!(
                prompt.contains(expected),
                "ChatRemote prompt missing Windows CUA rule '{expected}'"
            );
        }
    }

    #[test]
    fn desktop_harness_prompt_section_enforces_four_level_cua_and_anti_shell_rules() {
        for expected in [
            "Level 4 (Background / Zero Disruption",
            "Level 3 (Background Restore)",
            "Level 2 (Foreground Focus)",
            "Level 1 (System Mouse & Keyboard)",
            "desktop_observe",
            "desktop_act",
            "desktop_ui_action",
            "desktop_ui_tree(show_diff=true)",
            "window_state",
            "resize",
            "background=true",
            "PostMessage",
            "show_background",
            "hold_ms",
            "unsupported_framework",
            "desktop_list_apps",
            "desktop_launch_app",
            "desktop_list_windows",
            "desktop_window",
            "USER_ACTIVE",
            "[Desktop State]",
            "NEVER use `execute_shell_command` / PowerShell",
            "Start-Process",
            "Add-Type",
            "WScript.Shell",
            "SendKeys",
            "-Verb RunAs",
            "UIPI",
            "new_windows",
            "window_closed",
            "Never poll `desktop_screenshot`",
        ] {
            assert!(
                DESKTOP_HARNESS_PROMPT_SECTION.contains(expected),
                "DESKTOP_HARNESS_PROMPT_SECTION missing '{expected}'"
            );
        }
        assert!(
            DESKTOP_HARNESS_PROMPT_SECTION.len() < 2_600,
            "DESKTOP_HARNESS_PROMPT_SECTION should stay compact for KV-cache efficiency, got {} bytes",
            DESKTOP_HARNESS_PROMPT_SECTION.len()
        );
    }

    #[test]
    fn system_prompt_memory_ordering_is_kv_cache_invariant_across_different_user_prompts() {
        use gestu_storage::models::MemoryCategory;
        let mk = |key: &str, content: &str, hits: i32, cat: MemoryCategory| MemoryEntry {
            key: key.into(),
            content: content.into(),
            category: cat,
            created_at: 1_797_300_000_000,
            updated_at: 1_797_300_000_000,
            hit_count: hits,
            source: None,
        };
        let learnings = vec![
            mk("zeta_afterburner", "Check GPU fan curve in Afterburner", 1, MemoryCategory::Learning),
            mk("alpha_rust_tip", "Use Arc for cross-thread sharing", 5, MemoryCategory::Learning),
            mk("cooking_pasta", "Salt water generously", 2, MemoryCategory::Learning),
            mk("garden_soil", "Use compost in spring", 1, MemoryCategory::Learning),
            mk("travel_packing", "Bring adapters", 1, MemoryCategory::Learning),
            mk("browser_tabs", "Close idle tabs", 3, MemoryCategory::Learning),
        ];
        let errors = vec![
            mk("err_uipi", "Elevated window blocks SendInput", 2, MemoryCategory::Error),
            mk("err_cargo", "Clean target dir on lock errors", 4, MemoryCategory::Error),
        ];

        let turn1 = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: "You are Gestu.",
            has_tools: true,
            memory_enabled: true,
            learning_memories: &learnings,
            error_memories: &errors,
            user_prompt: Some("Fix the Rust borrow error in cargo"),
            ..Default::default()
        });
        let turn2 = build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: "You are Gestu.",
            has_tools: true,
            memory_enabled: true,
            learning_memories: &learnings,
            error_memories: &errors,
            user_prompt: Some("Open MSI Afterburner and inspect GPU fan curve"),
            ..Default::default()
        });
        assert_eq!(
            turn1, turn2,
            "system prompt must remain byte-for-byte identical across different user prompts for KV-cache stability"
        );

        // Turn-specific recall still works via user-turn helper without mutating system prompt.
        let recalled = format_turn_recalled_memories(
            &learnings,
            Some("Check MSI Afterburner GPU fan curve"),
            None,
            2,
        )
        .expect("recalled turn memories");
        assert!(recalled.contains("zeta_afterburner"));
    }

    #[test]
    fn dynamic_ui_false_omits_all_gestu_ui_and_widget_references_in_remote_and_local_prompts() {
        for variant in [
            SystemPromptVariant::ChatRemote,
            SystemPromptVariant::ChatLocal,
        ] {
            let prompt = build_chat_system_prompt(&ChatSystemPromptParams {
                variant: Some(variant),
                soul: "You are Gestu.",
                has_tools: true,
                memory_enabled: true,
                scheduling_enabled: true,
                dynamic_ui: false,
                vector_art: true,
                last_ui_issues: Some("- stale issue".into()),
                last_widget_report: Some("- stale report".into()),
                ..Default::default()
            });
            for forbidden in [
                "gestu-ui",
                "gestu-widget",
                "gestu-art",
                "Gestu UI",
                "## Dynamic UI",
                "## Live Widgets",
                "## Interactive UI & Widgets",
                "## UI Issues In Your Last Layout",
                "## Live Widget Report For Your Last Answer",
            ] {
                assert!(
                    !prompt.contains(forbidden),
                    "variant {variant:?} with dynamic_ui=false must not contain '{forbidden}'"
                );
            }
            assert!(
                prompt.contains("## Tool Use"),
                "variant {variant:?} with has_tools=true must still include Tool Use rules"
            );
        }
    }
}
