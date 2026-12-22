use std::collections::BTreeMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use gestu_storage::settings::AppSettings;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::gates::DestructiveActionType;
use crate::registry::{Tool, ToolContext, ToolEffect};

pub const MAX_SKILL_ID_LEN: usize = 64;
pub const MAX_SKILL_DESCRIPTION_LEN: usize = 1024;
const MAX_SKILL_FILE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillFrontmatter {
    pub id: String,
    pub description: String,
    #[serde(default)]
    pub triggers: Vec<String>,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkillSource {
    Bundled,
    LocalData,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillEntry {
    pub id: String,
    pub display_name: String,
    pub description: String,
    #[serde(default)]
    pub triggers: Vec<String>,
    pub body: String,
    pub source: SkillSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub enabled: bool,
}

pub fn is_valid_skill_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_SKILL_ID_LEN {
        return false;
    }
    let bytes = id.as_bytes();
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    let mut prev_hyphen = false;
    for &b in bytes {
        if b == b'-' {
            if prev_hyphen {
                return false;
            }
            prev_hyphen = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    true
}

/// Normalizes a free-form skill name (e.g. `"Blackjack Coach"` or `"code_audit"`) into a valid
/// lowercase single-hyphen skill id (`"blackjack-coach"`, `"code-audit"`).
pub fn slugify_skill_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_hyphen = true;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
            prev_hyphen = false;
        } else if !prev_hyphen {
            out.push('-');
            prev_hyphen = true;
        }
        if out.len() >= MAX_SKILL_ID_LEN {
            break;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn yaml_scalar(value: &str) -> String {
    let clean = value.replace(['\r', '\n'], " ").trim().to_string();
    let needs_quotes = clean.is_empty()
        || clean.contains(':')
        || clean.contains('#')
        || clean.contains('"')
        || clean.contains('\'')
        || clean.contains('[')
        || clean.contains(']')
        || clean.contains(',');
    if needs_quotes {
        format!("\"{}\"", clean.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        clean
    }
}

/// Builds a validated `SKILL.md` document from structured fields and verifies it parses back
/// cleanly via [`parse_skill_frontmatter`].
pub fn render_skill_markdown(
    raw_name: &str,
    description: &str,
    triggers: &[String],
    instructions: &str,
) -> Result<String, String> {
    let id = slugify_skill_id(raw_name);
    if !is_valid_skill_id(&id) {
        return Err(format!(
            "Invalid skill name '{raw_name}' (could not derive a lowercase kebab-case id)."
        ));
    }
    let desc = description.replace(['\r', '\n'], " ").trim().to_string();
    if desc.is_empty() {
        return Err("'description' must be non-empty.".into());
    }
    if desc.chars().count() > MAX_SKILL_DESCRIPTION_LEN {
        return Err(format!(
            "'description' must be <= {MAX_SKILL_DESCRIPTION_LEN} characters."
        ));
    }
    let body = instructions.trim();
    if body.is_empty() {
        return Err("'instructions' must be non-empty.".into());
    }

    let mut clean_triggers: Vec<String> = Vec::new();
    for t in triggers {
        let trimmed = t.replace(['\r', '\n'], " ").trim().to_string();
        if !trimmed.is_empty()
            && !clean_triggers
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&trimmed))
        {
            clean_triggers.push(trimmed);
        }
    }

    let mut md = format!("---\nname: {id}\ndescription: {}\n", yaml_scalar(&desc));
    if !clean_triggers.is_empty() {
        md.push_str("triggers:\n");
        for t in &clean_triggers {
            md.push_str(&format!("  - {}\n", yaml_scalar(t)));
        }
    }
    md.push_str("---\n\n");
    md.push_str(body);
    md.push('\n');

    // Guarantee generated SKILL.md passes strict parser validation before writing.
    parse_skill_frontmatter(&md)?;
    Ok(md)
}

pub fn skill_display_name(id: &str) -> String {
    id.split('-')
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().to_string();
                    s.push_str(chars.as_str());
                    s
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parses `SKILL.md` YAML frontmatter (`name`, `description`, optional `triggers`) and markdown body.
/// Matches `SkillFrontmatterParser.kt` validation rules.
pub fn parse_skill_frontmatter(source: &str) -> Result<SkillFrontmatter, String> {
    let normalized = source.replace("\r\n", "\n");
    let trimmed = normalized.trim_start();
    let Some(after_open) = trimmed.strip_prefix("---\n") else {
        return Err("Missing frontmatter (must start with '---').".to_string());
    };
    let Some(close_idx) = after_open.find("\n---") else {
        return Err("Frontmatter not closed (expected a second '---').".to_string());
    };
    let frontmatter = &after_open[..close_idx];
    let rest = &after_open[close_idx + 4..];
    // Skip any remaining characters on the closing `---` line before trimming leading newlines.
    let body = rest
        .strip_prefix('\n')
        .or_else(|| rest.find('\n').map(|i| &rest[i + 1..]))
        .unwrap_or(rest)
        .trim_start_matches('\n')
        .to_string();

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut triggers: Vec<String> = Vec::new();
    let mut in_triggers_list = false;

    let fm_lines: Vec<&str> = frontmatter.lines().collect();
    let mut idx = 0usize;
    while idx < fm_lines.len() {
        let raw_line = fm_lines[idx];
        let line = raw_line.trim_end();
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() || trimmed_line.starts_with('#') {
            idx += 1;
            continue;
        }
        if in_triggers_list {
            if let Some(item) = trimmed_line.strip_prefix('-') {
                let val = strip_quotes(item.trim());
                if !val.is_empty() && !triggers.iter().any(|t| t.eq_ignore_ascii_case(&val)) {
                    triggers.push(val);
                }
                idx += 1;
                continue;
            } else {
                in_triggers_list = false;
            }
        }
        let Some(sep_idx) = line.find(':') else {
            idx += 1;
            continue;
        };
        if sep_idx == 0 {
            idx += 1;
            continue;
        }
        let key = line[..sep_idx].trim();
        let raw_val = line[sep_idx + 1..].trim();
        match key {
            "name" => name = Some(strip_quotes(raw_val)),
            "description" => {
                if let Some(block_style) = parse_yaml_block_scalar_header(raw_val) {
                    let (collected, next_idx) =
                        collect_yaml_block_scalar(&fm_lines, idx + 1, block_style);
                    description = Some(collected);
                    idx = next_idx;
                    continue;
                } else {
                    description = Some(strip_quotes(raw_val));
                }
            }
            "triggers" => {
                triggers.clear();
                if raw_val.is_empty() {
                    in_triggers_list = true;
                } else {
                    let inner = raw_val
                        .strip_prefix('[')
                        .and_then(|s| s.strip_suffix(']'))
                        .unwrap_or(raw_val);
                    for part in inner.split(',') {
                        let val = strip_quotes(part.trim());
                        if !val.is_empty() && !triggers.iter().any(|t| t.eq_ignore_ascii_case(&val))
                        {
                            triggers.push(val);
                        }
                    }
                }
            }
            _ => {}
        }
        idx += 1;
    }

    let id = name.ok_or_else(|| "Missing 'name' in frontmatter.".to_string())?;
    if id.len() > MAX_SKILL_ID_LEN {
        return Err(format!("'name' must be <= {MAX_SKILL_ID_LEN} characters."));
    }
    if !is_valid_skill_id(&id) {
        return Err(
            "'name' must be lowercase letters, digits, and single hyphens only.".to_string(),
        );
    }

    let desc = description.ok_or_else(|| "Missing 'description' in frontmatter.".to_string())?;
    if desc.is_empty() {
        return Err("'description' must be non-empty.".to_string());
    }
    if desc.chars().count() > MAX_SKILL_DESCRIPTION_LEN {
        return Err(format!(
            "'description' must be <= {MAX_SKILL_DESCRIPTION_LEN} characters."
        ));
    }

    Ok(SkillFrontmatter {
        id,
        description: desc,
        triggers,
        body,
    })
}

#[derive(Clone, Copy)]
enum YamlBlockStyle {
    Folded,
    Literal,
}

fn parse_yaml_block_scalar_header(raw_val: &str) -> Option<YamlBlockStyle> {
    let val = raw_val.split('#').next().unwrap_or("").trim();
    let mut chars = val.chars();
    let style = match chars.next()? {
        '>' => YamlBlockStyle::Folded,
        '|' => YamlBlockStyle::Literal,
        _ => return None,
    };
    let rest: String = chars.collect();
    // Valid YAML block scalar modifiers are optional digits (1..9) and chomp indicator ('-' or '+').
    if rest.chars().all(|c| matches!(c, '-' | '+' | '1'..='9')) {
        Some(style)
    } else {
        None
    }
}

fn collect_yaml_block_scalar(
    lines: &[&str],
    start: usize,
    style: YamlBlockStyle,
) -> (String, usize) {
    let mut idx = start;
    let mut block_lines: Vec<&str> = Vec::new();
    let mut base_indent: Option<usize> = None;

    while idx < lines.len() {
        let raw = lines[idx].trim_end();
        if raw.trim().is_empty() {
            block_lines.push("");
            idx += 1;
            continue;
        }
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        if indent == 0 {
            break;
        }
        let min_indent = *base_indent.get_or_insert(indent);
        if indent < min_indent {
            break;
        }
        block_lines.push(&raw[min_indent.min(raw.len())..]);
        idx += 1;
    }

    while block_lines.last().is_some_and(|l| l.is_empty()) {
        block_lines.pop();
    }

    let text = match style {
        YamlBlockStyle::Literal => block_lines.join("\n"),
        YamlBlockStyle::Folded => {
            let mut out = String::new();
            let mut prev_empty = false;
            for l in block_lines {
                let t = l.trim();
                if t.is_empty() {
                    if !out.is_empty() && !prev_empty {
                        out.push(' ');
                    }
                    prev_empty = true;
                } else {
                    if !out.is_empty() && !prev_empty {
                        out.push(' ');
                    }
                    out.push_str(t);
                    prev_empty = false;
                }
            }
            out
        }
    };
    (text.trim().to_string(), idx)
}

fn strip_quotes(raw: &str) -> String {
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw.to_string()
    }
}

pub fn bundled_skills() -> Vec<SkillFrontmatter> {
    let raw_docs: &[&str] = &[
        "---\nname: code-review\ndescription: Structured code review focusing on correctness, security, edge cases, and tests.\ntriggers: [review, audit, pr review]\n---\nWhen reviewing code:\n1. Check correctness, ownership/concurrency bugs, and error handling.\n2. Check security boundaries (injection, SSRF, path traversal, auth).\n3. Cite exact file paths and line numbers for every finding.\n",
        "---\nname: plan-execute\ndescription: Break down complex multi-step engineering tasks into a concise plan before editing.\ntriggers: [plan, architecture, refactor]\n---\nBefore making multi-file edits:\n1. Inspect affected files and public API contracts.\n2. List ordered implementation steps and verification tests.\n3. Execute step by step, verifying with tests after changes.\n",
        "---\nname: research-brief\ndescription: Synthesize multi-source findings into a concise, cited executive brief.\ntriggers: [research, compare, brief]\n---\nProduce a crisp summary with:\n- Bottom-line recommendation\n- Key findings with sources\n- Tradeoffs and open risks\n",
        "---\nname: skill-creator\ndescription: Create or update reusable Gestu SKILL.md workflows cleanly in Harness or Chat using the built-in skill_create tool.\ntriggers: [create a skill, create skill, make a skill, new skill, build a skill, write a skill, add a skill, custom skill, own skill, into a skill, as a skill, author a skill, update skill, update a skill]\n---\nWhen the user asks you to create or update a Gestu skill:\n1. ALWAYS call `skill_create(name, description, instructions, triggers?, scope?)` — do NOT guess arbitrary folders or write malformed SKILL.md files manually.\n2. Choose a short lowercase kebab-case `name` (e.g. `release-check`), a clear 1-sentence `description`, 2-5 concise `triggers` phrases, and actionable step-by-step markdown `instructions`.\n3. Choose `scope=\"workspace\"` for project-specific skills inside the current Harness repo (`.gestu-harness/skills/<name>/SKILL.md`), or `scope=\"global\"` (default) so the skill works across all chats, projects, and Harness (`<data_dir>/skills/<name>/SKILL.md`).\n4. After `skill_create` succeeds, report the skill's `/<name>` slash trigger, scope, and saved file path.\n",
        "---\nname: subagents\ndescription: Delegate parallel research, shell verification, isolated git-worktree coding, and isolated-profile web browsing cleanly using Gestu's built-in subagent tools.\ntriggers: [subagent, subagents, spawn worker, parallel agents, delegate task, fan out, multi-agent, worktree worker, background worker]\n---\nWhen orchestrating work with Gestu subagents in Harness or Chat:\n1. **Pick the right mode** (explicit `mode` is validated — do not invent unknown modes):\n   - `readonly` (default): Safe research, codebase exploration, log/git inspection, read-only PowerShell (strictly sandboxed, no writes/network), and isolated web research.\n   - `shell`: Run builds, test suites, linters, or CLI commands in the workspace without creating a git worktree.\n   - `worktree`: Parallel code edits on an isolated git worktree branch (`gestu/sub-*`) with full file/patch/shell tools so multiple workers never collide on the same working tree.\n   - Pass `workspace` explicitly if you want a subagent to target a specific project/repo folder instead of the default workspace.\n2. **Sync vs Async parallel fan-out**:\n   - Use `subagent` for a single focused delegation whose answer you need right away.\n   - Use `subagent_spawn` to launch multiple independent workers in parallel (returns `agent_id` immediately), then collect results with `subagent_status(agent_id, wait_seconds=15..60)` — never tight-poll with `wait_seconds=0` in a loop.\n   - Use `subagent_message(agent_id, message, wait?)` to continue an existing worker with its full multi-turn history and worktree intact.\n   - Use `subagent_list` to inspect active/persisted workers and `subagent_kill(agent_id, remove_worktree?)` to cancel stalled workers or clean up finished worktrees + `gestu/sub-*` branches.\n3. **Isolated browser profiles & multi-tab browsing**:\n   - Every subagent automatically gets its own isolated WebView2 browser profile (`sub-<id>`) unless you pass a custom `browser_profile` name (or `browser_profile: \"none\"` to disable browser access). Separate profiles isolate cookies, logins, localStorage, and tabs so subagents never clobber the user's `default` profile or each other.\n   - Inside a browser-enabled worker (or the parent), use `browser_tabs(action=\"list\"|\"new\"|\"switch\"|\"close\")` to work across multiple tabs in parallel, and pass `tab_id` / `profile` on `browser_*` tools to target a specific tab without stealing focus.\n   - **Destructive cleanup rule**: Purging browser profiles (`browser_tabs(action=\"purge_profile\" | \"purge_subagent_profiles\")`) permanently deletes saved cookies and profile data on disk. Subagents cannot purge profiles; only the parent may invoke purge actions, and Gestu always requires explicit interactive user approval.\n4. **Write crisp, self-contained prompts**:\n   - Give each worker a distinct `role` (2–5 words), exact file paths or URLs, concrete scope boundaries (which files it owns), and the exact output format to return.\n   - Subagents cannot spawn nested subagents (depth is bounded at 1); synthesize all worker outputs yourself and verify builds/tests before finishing.\n",
        "---\nname: windows-control\ndescription: Expert Windows OS, window, tray, UI Automation, and keyboard-first desktop control playbook.\ntriggers: [windows control, desktop, desktop app, windows app, window, system tray, tray, minimized, minimize, maximize, task manager, task-manager, taskmgr, settings, ms-settings, clipboard, click, screenshot, screen, monitor, focus, launch, launch app, open app, open the app, open window, open notepad, open settings, open task manager, open afterburner, open calculator, open discord, open chrome, open spotify, open explorer, bring to front, switch to, snap window, afterburner]\n---\nWindows desktop playbook (NEVER use PowerShell `Start-Process`/`Get-Process`/`Add-Type`/`SendKeys` for GUI apps, windows, or input):\n1. **Observe (`desktop_observe` Set-of-Mark `[id]`)**:\n   - Call `desktop_observe` first for annotated `[id]` badges + `marks_legend`, or `desktop_list_windows` (`include_hidden_tray: true` returns `tray_icons` for tray/minimized apps).\n   - Launch apps/`ms-settings:` via `desktop_launch_app`; focus/restore/snap via `desktop_window`.\n2. **Batch (`desktop_act`, zero-hijack UIA)**:\n   - Run multi-step GUI sequences in one `desktop_act` call (`focus_window`, `mark_click`, `ui_action`, `type_text`, `press_keys`, `scroll`, `wait_settle`) with `observe=true` — `mark_click` uses zero-hijack UIA without moving the user's mouse!\n   - Off-screen/covered: `desktop_ui_action` (`scroll_into_view`/`invoke`/`toggle`/`set_value`), `desktop_scroll(direction=\"up\"|\"down\"|\"left\"|\"right\")`, or `Ctrl+Tab`/`F6`/`Alt+Space`.\n   - Clipboard & waits: `desktop_clipboard_read` / `desktop_clipboard_write`; prefer `settle_ms`/`wait_for_change_ms`/`expect_text` over blind `wait_ms`.\n3. **Loop recovery & UIPI**:\n   - On `no_visible_change: true`, re-run `desktop_observe` or switch modality (`desktop_ui_action`/keys) instead of repeating clicks.\n   - If `elevated: true` or UIPI blocks input, stop retrying immediately and guide the user.\n",
    ];
    raw_docs
        .iter()
        .filter_map(|doc| parse_skill_frontmatter(doc).ok())
        .collect()
}

pub struct SkillManager {
    settings: AppSettings,
    data_dir: PathBuf,
    workspace_dir: Option<PathBuf>,
}

impl SkillManager {
    pub fn new(settings: AppSettings, data_dir: PathBuf, workspace_dir: Option<PathBuf>) -> Self {
        Self {
            settings,
            data_dir,
            workspace_dir,
        }
    }

    pub fn local_skills_dir(&self) -> PathBuf {
        self.data_dir.join("skills")
    }

    /// Discovers skills across bundled defaults, `<data_dir>/skills`, `<workspace>/.gestu-harness/skills`,
    /// and `<workspace>/.agents/skills` (later layers override earlier ones by ID).
    pub fn list_skills(&self) -> Vec<SkillEntry> {
        let mut by_id: BTreeMap<String, SkillEntry> = BTreeMap::new();

        for b in bundled_skills() {
            let enabled = self.settings.is_skill_enabled(&b.id);
            let display_name = skill_display_name(&b.id);
            by_id.insert(
                b.id.clone(),
                SkillEntry {
                    id: b.id,
                    display_name,
                    description: b.description,
                    triggers: b.triggers,
                    body: b.body,
                    source: SkillSource::Bundled,
                    path: None,
                    enabled,
                },
            );
        }

        let mut scan_roots: Vec<(PathBuf, SkillSource)> = Vec::new();
        if self.settings.include_external_skills()
            && let Ok(profile) = std::env::var("USERPROFILE")
        {
            let home = PathBuf::from(profile);
            scan_roots.push((home.join(".claude").join("skills"), SkillSource::LocalData));
            scan_roots.push((home.join(".agents").join("skills"), SkillSource::LocalData));
        }
        scan_roots.push((self.local_skills_dir(), SkillSource::LocalData));
        if let Some(ws) = &self.workspace_dir {
            scan_roots.push((ws.join(".claude").join("skills"), SkillSource::Workspace));
            scan_roots.push((ws.join(".claude").join("commands"), SkillSource::Workspace));
            scan_roots.push((
                ws.join(".gestu-harness").join("skills"),
                SkillSource::Workspace,
            ));
            scan_roots.push((ws.join(".agents").join("skills"), SkillSource::Workspace));
        }

        for (root, source) in scan_roots {
            for (path, fm) in scan_skill_dir(&root) {
                let enabled = self.settings.is_skill_enabled(&fm.id);
                let display_name = skill_display_name(&fm.id);
                by_id.insert(
                    fm.id.clone(),
                    SkillEntry {
                        id: fm.id,
                        display_name,
                        description: fm.description,
                        triggers: fm.triggers,
                        body: fm.body,
                        source,
                        path: Some(path),
                        enabled,
                    },
                );
            }
        }

        by_id.into_values().collect()
    }

    pub fn get_skill(&self, id: &str) -> Option<SkillEntry> {
        let norm = id.trim().to_ascii_lowercase();
        self.list_skills()
            .into_iter()
            .find(|s| s.id.eq_ignore_ascii_case(&norm))
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) {
        self.settings.set_skill_enabled(id, enabled);
    }

    pub fn is_external_home_skill(&self, skill: &SkillEntry) -> bool {
        skill.source == SkillSource::LocalData
            && skill
                .path
                .as_ref()
                .is_some_and(|p| !p.starts_with(self.local_skills_dir()))
    }

    /// Whether `skill` is accessible on the user's current plan.
    /// Bundled skills stay Free; custom local/workspace skills require [`ProFeature::CustomSkills`].
    pub fn is_skill_accessible(&self, skill: &SkillEntry) -> bool {
        skill.source == SkillSource::Bundled
            || !gestu_llm::pro::is_feature_locked_now(
                gestu_llm::pro::ProFeature::CustomSkills,
                &self.settings,
            )
    }

    pub fn enabled_skill_ids(&self) -> Vec<String> {
        self.list_skills()
            .into_iter()
            .filter(|s| s.enabled && self.is_skill_accessible(s))
            .map(|s| s.id)
            .collect()
    }

    pub fn active_skill_ids_for(&self, user_prompt: Option<&str>, is_local: bool) -> Vec<String> {
        let Some(prompt) = user_prompt.map(str::trim).filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        let cap = if is_local { 1 } else { 2 };
        self.match_triggers(prompt)
            .into_iter()
            .take(cap)
            .map(|s| s.id)
            .collect()
    }

    /// Builds a compact system-prompt section listing enabled skills (and auto-attaching full
    /// instructions for triggered skills).
    pub fn render_prompt_section(&self, user_prompt: Option<&str>) -> Option<String> {
        self.render_prompt_section_for(user_prompt, false)
    }

    /// Cache-friendly, priority-sorted skills section:
    /// Workspace → Gestu LocalData → Bundled → External home skills, with tighter caps for local
    /// models to eliminate context bloat.
    pub fn render_prompt_section_for(
        &self,
        user_prompt: Option<&str>,
        is_local: bool,
    ) -> Option<String> {
        let mut enabled: Vec<SkillEntry> = self
            .list_skills()
            .into_iter()
            .filter(|s| s.enabled && self.is_skill_accessible(s))
            .collect();
        if enabled.is_empty() {
            return None;
        }
        let local_root = self.local_skills_dir();
        enabled.sort_by(|a, b| {
            let rank = |s: &SkillEntry| -> u8 {
                match s.source {
                    SkillSource::Workspace => 0,
                    SkillSource::LocalData
                        if s.path.as_ref().is_some_and(|p| p.starts_with(&local_root)) =>
                    {
                        1
                    }
                    SkillSource::Bundled => 2,
                    SkillSource::LocalData => 3,
                }
            };
            rank(a).cmp(&rank(b)).then_with(|| a.id.cmp(&b.id))
        });

        let max_index = if is_local { 10 } else { 16 };
        let max_desc = if is_local { 64 } else { 84 };
        let max_auto = if is_local { 1 } else { 2 };
        let max_body = if is_local { 1_500 } else { 2_200 };

        let mut out = String::from(
            "## Available Skills\nSkills hold on-demand multi-step workflows (0 body tokens until loaded). Call `skill_load(id)` when relevant, or `skill_create(name, description, instructions, triggers?, scope?)` for reusable workflows (`scope=\"global\"` or `scope=\"workspace\"`) instead of bloating `memory_store`:\n",
        );
        for s in enabled.iter().take(max_index) {
            let one_line = s
                .description
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let desc: String = if one_line.chars().count() > max_desc {
                let mut d: String = one_line.chars().take(max_desc.saturating_sub(1)).collect();
                d.push('…');
                d
            } else {
                one_line
            };
            out.push_str(&format!("- `{}`: {desc}\n", s.id));
        }
        if enabled.len() > max_index {
            out.push_str(&format!(
                "- *(+{} more — call `skill_list` to inspect)*\n",
                enabled.len() - max_index
            ));
        }
        if let Some(prompt) = user_prompt.map(str::trim).filter(|s| !s.is_empty()) {
            let triggered = self.match_triggers(prompt);
            for skill in triggered.into_iter().take(max_auto) {
                let body: String = skill.body.chars().take(max_body).collect();
                out.push_str(&format!(
                    "\n### Auto-Activated Skill: `{}`\n{}\n",
                    skill.id,
                    body.trim()
                ));
            }
        }
        Some(out.trim_end().to_string())
    }

    pub fn install_skill(&self, raw_skill_md: &str) -> Result<SkillEntry, String> {
        if gestu_llm::pro::is_feature_locked_now(
            gestu_llm::pro::ProFeature::CustomSkills,
            &self.settings,
        ) {
            return Err(gestu_llm::pro::ProFeature::CustomSkills.locked_message());
        }
        let fm = parse_skill_frontmatter(raw_skill_md)?;
        let skill_dir = self.local_skills_dir().join(&fm.id);
        fs::create_dir_all(&skill_dir)
            .map_err(|e| format!("Failed to create skill directory: {e}"))?;
        let skill_path = skill_dir.join("SKILL.md");
        fs::write(&skill_path, raw_skill_md.as_bytes())
            .map_err(|e| format!("Failed to write SKILL.md: {e}"))?;
        self.settings.set_skill_enabled(&fm.id, true);
        let display_name = skill_display_name(&fm.id);
        Ok(SkillEntry {
            id: fm.id,
            display_name,
            description: fm.description,
            triggers: fm.triggers,
            body: fm.body,
            source: SkillSource::LocalData,
            path: Some(skill_path),
            enabled: true,
        })
    }

    pub fn workspace_skills_dir(&self) -> Option<PathBuf> {
        self.workspace_dir
            .as_ref()
            .map(|ws| ws.join(".gestu-harness").join("skills"))
    }

    pub fn install_skill_in_workspace(&self, raw_skill_md: &str) -> Result<SkillEntry, String> {
        if gestu_llm::pro::is_feature_locked_now(
            gestu_llm::pro::ProFeature::CustomSkills,
            &self.settings,
        ) {
            return Err(gestu_llm::pro::ProFeature::CustomSkills.locked_message());
        }
        let ws_skills = self.workspace_skills_dir().ok_or_else(|| {
            "No active workspace directory configured for workspace skill.".to_string()
        })?;
        let fm = parse_skill_frontmatter(raw_skill_md)?;
        let skill_dir = ws_skills.join(&fm.id);
        fs::create_dir_all(&skill_dir)
            .map_err(|e| format!("Failed to create workspace skill directory: {e}"))?;
        let skill_path = skill_dir.join("SKILL.md");
        fs::write(&skill_path, raw_skill_md.as_bytes())
            .map_err(|e| format!("Failed to write workspace SKILL.md: {e}"))?;
        self.settings.set_skill_enabled(&fm.id, true);
        let display_name = skill_display_name(&fm.id);
        Ok(SkillEntry {
            id: fm.id,
            display_name,
            description: fm.description,
            triggers: fm.triggers,
            body: fm.body,
            source: SkillSource::Workspace,
            path: Some(skill_path),
            enabled: true,
        })
    }

    pub fn delete_skill(&self, id: &str) -> Result<bool, String> {
        let norm = id.trim().to_ascii_lowercase();
        if !is_valid_skill_id(&norm) {
            return Err(format!("Invalid skill id '{id}'"));
        }
        let skill_dir = self.local_skills_dir().join(&norm);
        if !skill_dir.exists() {
            return Ok(false);
        }
        fs::remove_dir_all(&skill_dir)
            .map_err(|e| format!("Failed to delete skill '{norm}': {e}"))?;
        Ok(true)
    }

    pub fn delete_workspace_skill(&self, id: &str) -> Result<bool, String> {
        let norm = id.trim().to_ascii_lowercase();
        if !is_valid_skill_id(&norm) {
            return Err(format!("Invalid skill id '{id}'"));
        }
        let Some(ws_skills) = self.workspace_skills_dir() else {
            return Ok(false);
        };
        let skill_dir = ws_skills.join(&norm);
        if !skill_dir.exists() {
            return Ok(false);
        }
        fs::remove_dir_all(&skill_dir)
            .map_err(|e| format!("Failed to delete workspace skill '{norm}': {e}"))?;
        Ok(true)
    }

    /// Matches enabled skills triggered by `/skill-id` prefix or trigger phrases in `user_text`,
    /// ranked so explicit `/skill-id` matches come first, followed by longest/most-specific trigger
    /// phrase matches (so phrases like `"create a skill"` outrank short 4-letter triggers).
    pub fn match_triggers(&self, user_text: &str) -> Vec<SkillEntry> {
        let lower = user_text.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return Vec::new();
        }
        let mut ranked: Vec<(u8, usize, SkillEntry)> = self
            .list_skills()
            .into_iter()
            .filter_map(|skill| {
                if !skill.enabled || !self.is_skill_accessible(&skill) {
                    return None;
                }
                let slash = format!("/{}", skill.id);
                if lower == slash || lower.starts_with(&format!("{slash} ")) {
                    return Some((2, skill.id.len(), skill));
                }
                let best_trigger_len = skill
                    .triggers
                    .iter()
                    .filter(|t| !t.is_empty() && lower.contains(&t.to_ascii_lowercase()))
                    .map(|t| t.len())
                    .max();
                best_trigger_len.map(|len| (1, len, skill))
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.id.cmp(&b.2.id))
        });
        ranked.into_iter().map(|(_, _, skill)| skill).collect()
    }
}

fn scan_skill_dir(root: &Path) -> Vec<(PathBuf, SkillFrontmatter)> {
    let mut found = Vec::new();
    let Ok(rd) = fs::read_dir(root) else {
        return found;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let candidate = if path.is_dir() {
            path.join("SKILL.md")
        } else if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("SKILL.md"))
        {
            path
        } else {
            continue;
        };
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_SKILL_FILE_BYTES {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&candidate) else {
            continue;
        };
        if let Ok(fm) = parse_skill_frontmatter(&raw) {
            found.push((candidate, fm));
        }
    }
    found
}

// --- Built-in Skill Tools ---

pub struct SkillListTool;
impl Tool for SkillListTool {
    fn id(&self) -> &'static str {
        "skill_list"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description:
                "List available Gestu skills (bundled, local, and workspace SKILL.md entries)."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "include_disabled": { "type": "boolean", "description": "Include disabled skills (default false)" }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let include_disabled = args
                .get("include_disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mgr = SkillManager::new(
                ctx.settings.clone(),
                ctx.data_dir.clone(),
                Some(ctx.workspace_dir.clone()),
            );
            let skills: Vec<Value> = mgr
                .list_skills()
                .into_iter()
                .filter(|s| mgr.is_skill_accessible(s) && (include_disabled || s.enabled))
                .map(|s| {
                    json!({
                        "id": s.id,
                        "display_name": s.display_name,
                        "description": s.description,
                        "triggers": s.triggers,
                        "source": s.source,
                        "enabled": s.enabled,
                    })
                })
                .collect();
            json!({
                "success": true,
                "count": skills.len(),
                "skills": skills,
            })
        })
    }
}

pub struct SkillLoadTool;
impl Tool for SkillLoadTool {
    fn id(&self) -> &'static str {
        "skill_load"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::ReadOnly
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Load the full instructions of an enabled skill by id.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Skill id (e.g. code-review)" }
                },
                "required": ["id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            if id.is_empty() {
                return json!({ "success": false, "error": "id is required" });
            }
            let mgr = SkillManager::new(
                ctx.settings.clone(),
                ctx.data_dir.clone(),
                Some(ctx.workspace_dir.clone()),
            );
            let Some(skill) = mgr.get_skill(id) else {
                return json!({ "success": false, "error": format!("Skill '{id}' not found") });
            };
            if !mgr.is_skill_accessible(&skill) {
                return json!({
                    "success": false,
                    "locked": true,
                    "error": gestu_llm::pro::ProFeature::CustomSkills.locked_message(),
                });
            }
            if !skill.enabled {
                return json!({ "success": false, "error": format!("Skill '{id}' is disabled in Settings") });
            }
            json!({
                "success": true,
                "id": skill.id,
                "display_name": skill.display_name,
                "description": skill.description,
                "triggers": skill.triggers,
                "source": skill.source,
                "path": skill.path.as_ref().map(|p| p.display().to_string()),
                "base_dir": skill.path.as_ref().and_then(|p| p.parent()).map(|p| p.display().to_string()),
                "instructions": skill.body,
            })
        })
    }
}

pub struct SkillCreateTool;
impl Tool for SkillCreateTool {
    fn id(&self) -> &'static str {
        "skill_create"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Create or update a SKILL.md skill and enable it immediately.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Kebab-case skill id (e.g. 'release-checklist')" },
                    "description": { "type": "string", "description": "1-sentence summary of what it does and when to use it" },
                    "instructions": { "type": "string", "description": "Markdown step-by-step instructions" },
                    "triggers": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Auto-activation trigger phrases"
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["global", "workspace"],
                        "description": "'global' (default) or 'workspace' (.gestu-harness/skills/)"
                    },
                    "raw_markdown": {
                        "type": "string",
                        "description": "Full SKILL.md with YAML frontmatter (alternative to separate fields)"
                    }
                }
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if gestu_llm::pro::is_feature_locked_now(
                gestu_llm::pro::ProFeature::CustomSkills,
                &ctx.settings,
            ) {
                return json!({
                    "success": false,
                    "locked": true,
                    "error": gestu_llm::pro::ProFeature::CustomSkills.locked_message(),
                });
            }
            let scope = args
                .get("scope")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| matches!(s.as_str(), "global" | "workspace"))
                .unwrap_or_else(|| "global".to_string());

            let raw_md = if let Some(raw) = args
                .get("raw_markdown")
                .or_else(|| args.get("content"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| s.starts_with("---"))
            {
                match parse_skill_frontmatter(raw) {
                    Ok(_) => raw.to_string(),
                    Err(e) => return json!({ "success": false, "error": e }),
                }
            } else {
                let name = args
                    .get("name")
                    .or_else(|| args.get("id"))
                    .or_else(|| args.get("skill_name"))
                    .or_else(|| args.get("title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let description = args
                    .get("description")
                    .or_else(|| args.get("summary"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let instructions = args
                    .get("instructions")
                    .or_else(|| args.get("body"))
                    .or_else(|| args.get("prompt"))
                    .or_else(|| args.get("content"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let mut triggers: Vec<String> = Vec::new();
                if let Some(arr) = args.get("triggers").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            triggers.push(s.to_string());
                        }
                    }
                } else if let Some(s) = args.get("triggers").and_then(|v| v.as_str()) {
                    for part in s.split(',') {
                        triggers.push(part.to_string());
                    }
                }
                match render_skill_markdown(name, description, &triggers, instructions) {
                    Ok(md) => md,
                    Err(e) => return json!({ "success": false, "error": e }),
                }
            };

            let fm = match parse_skill_frontmatter(&raw_md) {
                Ok(fm) => fm,
                Err(e) => return json!({ "success": false, "error": e }),
            };

            let mgr = SkillManager::new(
                ctx.settings.clone(),
                ctx.data_dir.clone(),
                Some(ctx.workspace_dir.clone()),
            );
            let target_path = if scope == "workspace" {
                mgr.workspace_skills_dir()
                    .map(|d| d.join(&fm.id).join("SKILL.md"))
                    .unwrap_or_else(|| mgr.local_skills_dir().join(&fm.id).join("SKILL.md"))
            } else {
                mgr.local_skills_dir().join(&fm.id).join("SKILL.md")
            };

            if !ctx.unattended
                && let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::HostFileWrite,
                        "Create Gestu skill",
                        format!("Save skill '/{}' ({scope})", fm.id),
                        vec![
                            ("Skill".into(), format!("/{}", fm.id)),
                            ("Scope".into(), scope.clone()),
                            ("Path".into(), target_path.display().to_string()),
                        ],
                        target_path.display().to_string(),
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({
                    "success": false,
                    "error": "User declined creating the skill.",
                });
            }

            let res = if scope == "workspace" {
                mgr.install_skill_in_workspace(&raw_md)
            } else {
                mgr.install_skill(&raw_md)
            };
            match res {
                Ok(entry) => json!({
                    "success": true,
                    "id": entry.id,
                    "display_name": entry.display_name,
                    "slash_command": format!("/{}", entry.id),
                    "description": entry.description,
                    "triggers": entry.triggers,
                    "scope": scope,
                    "source": entry.source,
                    "path": entry.path.as_ref().map(|p| p.display().to_string()),
                    "enabled": entry.enabled,
                }),
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub struct SkillDeleteTool;
impl Tool for SkillDeleteTool {
    fn id(&self) -> &'static str {
        "skill_delete"
    }
    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Delete a custom skill by id.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Skill id" },
                    "scope": { "type": "string", "enum": ["global", "workspace"], "description": "Target scope (default 'global')" }
                },
                "required": ["id"]
            }),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            if gestu_llm::pro::is_feature_locked_now(
                gestu_llm::pro::ProFeature::CustomSkills,
                &ctx.settings,
            ) {
                return json!({
                    "success": false,
                    "locked": true,
                    "error": gestu_llm::pro::ProFeature::CustomSkills.locked_message(),
                });
            }
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            if id.is_empty() {
                return json!({ "success": false, "error": "id is required" });
            }
            let scope = args
                .get("scope")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| matches!(s.as_str(), "global" | "workspace"))
                .unwrap_or_else(|| "global".to_string());

            if !ctx.unattended
                && let Some(gates) = &ctx.gates
                && !gates
                    .action
                    .confirm_action(
                        DestructiveActionType::HostFileDelete,
                        "Delete Gestu skill",
                        format!("Delete skill '/{id}' ({scope})"),
                        vec![
                            ("Skill".into(), format!("/{id}")),
                            ("Scope".into(), scope.clone()),
                        ],
                        id,
                        ctx.conversation_id.clone(),
                    )
                    .await
            {
                return json!({
                    "success": false,
                    "error": "User declined deleting the skill.",
                });
            }

            let mgr = SkillManager::new(
                ctx.settings.clone(),
                ctx.data_dir.clone(),
                Some(ctx.workspace_dir.clone()),
            );
            let res = if scope == "workspace" {
                mgr.delete_workspace_skill(id)
            } else {
                mgr.delete_skill(id)
            };
            match res {
                Ok(deleted) => {
                    json!({ "success": true, "id": id, "scope": scope, "deleted": deleted })
                }
                Err(e) => json!({ "success": false, "error": e }),
            }
        })
    }
}

pub fn skill_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(SkillListTool),
        Arc::new(SkillLoadTool),
        Arc::new(SkillCreateTool),
        Arc::new(SkillDeleteTool),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};
    use std::sync::Mutex;

    fn make_ctx(data_dir: PathBuf, ws_dir: PathBuf) -> ToolContext {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        ToolContext {
            settings: settings.clone(),
            data_dir,
            workspace_dir: ws_dir,
            conversation_id: Some("conv-skills".into()),
            unattended: false,
            pinned_notes: Arc::new(Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        }
    }

    #[test]
    fn bundled_subagents_skill_is_present_and_auto_triggers() {
        let root = std::env::temp_dir().join(format!("gestu-skill-sub-{}", uuid::Uuid::new_v4()));
        let data = root.join("data");
        let ws = root.join("workspace");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_ctx(data.clone(), ws.clone());

        let mgr = SkillManager::new(ctx.settings.clone(), data.clone(), Some(ws.clone()));
        let all = mgr.list_skills();
        assert!(
            all.iter()
                .any(|s| s.id == "subagents" && s.source == SkillSource::Bundled),
            "bundled `subagents` skill must be present"
        );
        let prompt_sec = mgr
            .render_prompt_section(Some("Can we spawn parallel subagents to inspect the repo?"))
            .expect("skills section");
        assert!(prompt_sec.contains("Auto-Activated Skill: `subagents`"));
        assert!(prompt_sec.contains("browser_profile"));
        assert!(prompt_sec.contains("purge_profile"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_windows_control_skill_triggers_on_desktop_intents_and_stays_silent_otherwise() {
        let root = std::env::temp_dir().join(format!("gestu-skill-win-{}", uuid::Uuid::new_v4()));
        let data = root.join("data");
        let ws = root.join("workspace");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_ctx(data.clone(), ws.clone());

        let mgr = SkillManager::new(ctx.settings.clone(), data.clone(), Some(ws.clone()));
        let all = mgr.list_skills();
        let skill = all
            .iter()
            .find(|s| s.id == "windows-control" && s.source == SkillSource::Bundled)
            .expect("bundled `windows-control` skill must be present");
        assert!(skill.enabled);
        assert!(mgr.is_skill_accessible(skill));
        assert!(
            skill.body.chars().count() <= 1_500,
            "windows-control body should fit local 1500-char auto-activation cap without truncation, got {}",
            skill.body.chars().count()
        );

        // Zero-body-token baseline on unrelated coding/chat prompts.
        for unrelated in [
            "What is 2 + 2?",
            "Explain Rust ownership and lifetimes",
            "What is OpenAI's latest API pricing?",
            "Open src/main.rs and check the imports",
            "Explain open source licensing",
            "Build a React app for my dashboard",
            "Deploy the app to production",
        ] {
            let sec = mgr
                .render_prompt_section_for(Some(unrelated), false)
                .expect("skills section");
            assert!(
                !sec.contains("Auto-Activated Skill: `windows-control`"),
                "unrelated prompt `{unrelated}` must not trigger windows-control"
            );
        }

        // Desktop / window / tray / app / monitor / task-manager / settings / click / launch intents trigger.
        for intent in [
            "Open MSI Afterburner from the system tray",
            "Switch Task Manager to the Performance tab",
            "Focus the minimized Discord window",
            "Move Chrome to my second monitor",
            "Launch Windows Settings",
            "Click the Save button on screen",
            "Open Notepad and type hello",
            "/windows-control",
        ] {
            let local_sec = mgr
                .render_prompt_section_for(Some(intent), true)
                .expect("skills section");
            assert!(
                local_sec.contains("Auto-Activated Skill: `windows-control`"),
                "intent `{intent}` must trigger windows-control"
            );
            for expected in [
                "desktop_observe",
                "[id]",
                "desktop_act",
                "mark_click",
                "desktop_list_windows",
                "include_hidden_tray: true",
                "tray_icons",
                "desktop_window",
                "desktop_launch_app",
                "Start-Process",
                "scroll_into_view",
                "desktop_scroll",
                "\"left\"|\"right\"",
                "desktop_clipboard_read",
                "desktop_clipboard_write",
                "wait_for_change_ms",
                "no_visible_change: true",
                "elevated: true",
            ] {
                assert!(
                    local_sec.contains(expected),
                    "local auto-activated windows-control missing `{expected}`"
                );
            }
            let obs_pos = local_sec.find("desktop_observe").unwrap();
            let act_pos = local_sec.find("desktop_act").unwrap();
            assert!(
                obs_pos < act_pos,
                "windows-control should lead with desktop_observe before desktop_act"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn skill_create_slugifies_writes_global_and_workspace_and_auto_triggers_creator() {
        let root =
            std::env::temp_dir().join(format!("gestu-skill-create-{}", uuid::Uuid::new_v4()));
        let data = root.join("data");
        let ws = root.join("workspace");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_ctx(data.clone(), ws.clone());
        // Unlock Pro for custom skill creation assertions; Free-tier lock is tested separately.
        ctx.settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);

        // Bundled `skill-creator` auto-triggers even when shorter generic triggers ("plan", "review")
        // also appear in the prompt.
        let mgr = SkillManager::new(ctx.settings.clone(), data.clone(), Some(ws.clone()));
        let prompt_sec = mgr
            .render_prompt_section(Some(
                "Can you create a skill to plan and review blackjack strategy?",
            ))
            .expect("skills section");
        assert!(prompt_sec.contains("Auto-Activated Skill: `skill-creator`"));
        assert!(prompt_sec.contains("skill_create("));

        // Workspace-scoped creation in Harness repo (`.gestu-harness/skills/<id>/SKILL.md`).
        let created_ws = SkillCreateTool
            .execute(
                json!({
                    "name": "Blackjack Strategy",
                    "description": "Play basic blackjack strategy: check totals and advise hit/stand.",
                    "triggers": ["blackjack", "deal hand"],
                    "instructions": "1. Read player & dealer cards.\n2. Apply basic strategy chart.",
                    "scope": "workspace"
                }),
                &ctx,
            )
            .await;
        assert_eq!(created_ws["success"], true, "got {created_ws}");
        assert_eq!(created_ws["id"], "blackjack-strategy");
        assert_eq!(created_ws["slash_command"], "/blackjack-strategy");
        assert!(
            ws.join(".gestu-harness")
                .join("skills")
                .join("blackjack-strategy")
                .join("SKILL.md")
                .is_file()
        );

        // Immediately loadable via `skill_load`.
        let loaded = SkillLoadTool
            .execute(json!({ "id": "blackjack-strategy" }), &ctx)
            .await;
        assert_eq!(loaded["success"], true);
        assert!(
            loaded["instructions"]
                .as_str()
                .unwrap()
                .contains("basic strategy")
        );

        // Global creation works too and can be deleted cleanly.
        let created_global = SkillCreateTool
            .execute(
                json!({
                    "name": "daily_standup",
                    "description": "Summarize daily engineering progress.",
                    "instructions": "List completed items, blockers, and next steps."
                }),
                &ctx,
            )
            .await;
        assert_eq!(created_global["success"], true);
        assert_eq!(created_global["id"], "daily-standup");
        assert!(
            data.join("skills")
                .join("daily-standup")
                .join("SKILL.md")
                .is_file()
        );

        let del = SkillDeleteTool
            .execute(json!({ "id": "daily-standup", "scope": "global" }), &ctx)
            .await;
        assert_eq!(del["deleted"], true);
        assert!(!data.join("skills").join("daily-standup").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_skill_frontmatter_handles_yaml_folded_and_literal_block_descriptions() {
        let folded = "---\nname: power-pairs-blackjack\ndescription: >-\n  Play OLG Power Pairs Aces High Blackjack demo cleanly\n  using basic strategy and ledger tracking.\ntriggers:\n  - blackjack\n  - power pairs\n---\nStep 1: Read cards.\n";
        let fm = parse_skill_frontmatter(folded).expect("folded YAML should parse");
        assert_eq!(fm.id, "power-pairs-blackjack");
        assert_eq!(
            fm.description,
            "Play OLG Power Pairs Aces High Blackjack demo cleanly using basic strategy and ledger tracking."
        );
        assert_eq!(fm.triggers, vec!["blackjack", "power pairs"]);
        assert!(fm.body.contains("Step 1: Read cards."));

        let literal =
            "---\nname: release-check\ndescription: |\n  Line one.\n  Line two.\n---\nBody.\n";
        let fm2 = parse_skill_frontmatter(literal).expect("literal YAML should parse");
        assert_eq!(fm2.description, "Line one.\nLine two.");
    }

    #[tokio::test]
    async fn memory_tools_enforce_length_cap_and_warn_on_skill_overlap() {
        use crate::common::{MAX_MEMORY_TOOL_CONTENT_CHARS, MemoryLearnTool, MemoryStoreTool};
        let root = std::env::temp_dir().join(format!("gestu-mem-hygiene-{}", uuid::Uuid::new_v4()));
        let data = root.join("data");
        let ws = root.join("workspace");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_ctx(data.clone(), ws.clone());
        ctx.settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);

        // Create a skill first so overlap detection triggers.
        let created = SkillCreateTool
            .execute(
                json!({
                    "name": "olg-three-card-poker",
                    "description": "Play OLG three card poker.",
                    "instructions": "Play Q-6-4 strategy."
                }),
                &ctx,
            )
            .await;
        assert_eq!(created["success"], true);

        // Oversized memory is rejected with guidance pointing to skill_create / memory_log.
        let big = MemoryStoreTool
            .execute(
                json!({
                    "key": "verbose_note",
                    "content": "a".repeat(MAX_MEMORY_TOOL_CONTENT_CHARS + 30)
                }),
                &ctx,
            )
            .await;
        assert_eq!(big["success"], false);
        assert!(big["error"].as_str().unwrap().contains("skill_create"));

        // Concise memory with optional category succeeds and flags skill overlap.
        let approved = crate::tests::approve_memory(
            &ctx.settings,
            &data,
            "memory_store",
            json!({
                "key": "olg_three_card_poker",
                "content": "Uses Q-6-4 strategy in demo.",
                "category": "LEARNING"
            }),
        )
        .await;
        let dup: serde_json::Value = serde_json::from_str(&approved.content).unwrap();
        assert_eq!(dup["success"], true);
        assert!(
            dup["overlap_warning"]
                .as_str()
                .unwrap_or("")
                .contains("olg-three-card-poker")
        );

        // Oversized MemoryLearnTool call is also rejected cleanly.
        let big_learn = MemoryLearnTool
            .execute(
                json!({
                    "key": "huge_learning",
                    "content": "b".repeat(MAX_MEMORY_TOOL_CONTENT_CHARS + 10),
                    "category": "LEARNING"
                }),
                &ctx,
            )
            .await;
        assert_eq!(big_learn["success"], false);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn free_tier_locks_custom_skills_scheduling_over_two_heartbeat_tasks_and_soul_promotion()
    {
        use crate::common::{PromoteLearningTool, ScheduleTaskTool};

        let root = std::env::temp_dir().join(format!("gestu-free-gates-{}", uuid::Uuid::new_v4()));
        let data = root.join("data");
        let ws = root.join("workspace");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let ctx = make_ctx(data.clone(), ws.clone());

        // 1. Custom skill creation is locked on Free, while bundled skills stay readable.
        let create_res = SkillCreateTool
            .execute(
                json!({
                    "name": "locked-skill",
                    "description": "Should be blocked on Free.",
                    "instructions": "Do things."
                }),
                &ctx,
            )
            .await;
        assert_eq!(create_res["success"], false);
        assert_eq!(create_res["locked"], true);

        let load_bundled = SkillLoadTool
            .execute(json!({ "id": "subagents" }), &ctx)
            .await;
        assert_eq!(load_bundled["success"], true);

        // 2. Free tier allows 2 TIME/CRON scheduled tasks, blocks the 3rd, and blocks on_heartbeat.
        for i in 1..=2 {
            let ok = ScheduleTaskTool
                .execute(
                    json!({
                        "description": format!("Task {i}"),
                        "prompt": format!("Run task {i}"),
                        "cron": "0 9 * * *"
                    }),
                    &ctx,
                )
                .await;
            assert_eq!(ok["success"], true, "task {i} should succeed on Free: {ok}");
        }
        let third = ScheduleTaskTool
            .execute(
                json!({
                    "description": "Task 3",
                    "prompt": "Run task 3",
                    "cron": "0 10 * * *"
                }),
                &ctx,
            )
            .await;
        assert_eq!(third["success"], false);
        assert_eq!(third["locked"], true);

        let hb_task = ScheduleTaskTool
            .execute(
                json!({
                    "description": "Standing heartbeat rule",
                    "prompt": "Check inbox",
                    "on_heartbeat": true
                }),
                &ctx,
            )
            .await;
        assert_eq!(hb_task["success"], false);
        assert_eq!(hb_task["locked"], true);

        // 3. Creating memories stays Free, while promoting into SOUL is locked on Free.
        let mem = crate::tests::approve_memory(
            &ctx.settings,
            &data,
            "memory_store",
            json!({ "key": "pref_lang", "content": "User prefers Rust." }),
        )
        .await;
        assert!(mem.succeeded);

        let promo = PromoteLearningTool
            .execute(json!({ "key": "pref_lang", "reason": "Confirmed" }), &ctx)
            .await;
        assert_eq!(promo["success"], false);
        assert_eq!(promo["locked"], true);

        let _ = std::fs::remove_dir_all(&root);
    }
}
