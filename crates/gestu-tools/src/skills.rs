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

    for raw_line in frontmatter.lines() {
        let line = raw_line.trim_end();
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() || trimmed_line.starts_with('#') {
            continue;
        }
        if in_triggers_list {
            if let Some(item) = trimmed_line.strip_prefix('-') {
                let val = strip_quotes(item.trim());
                if !val.is_empty() && !triggers.iter().any(|t| t.eq_ignore_ascii_case(&val)) {
                    triggers.push(val);
                }
                continue;
            } else {
                in_triggers_list = false;
            }
        }
        let Some(sep_idx) = line.find(':') else {
            continue;
        };
        if sep_idx == 0 {
            continue;
        }
        let key = line[..sep_idx].trim();
        let raw_val = line[sep_idx + 1..].trim();
        match key {
            "name" => name = Some(strip_quotes(raw_val)),
            "description" => description = Some(strip_quotes(raw_val)),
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
                        if !val.is_empty()
                            && !triggers.iter().any(|t| t.eq_ignore_ascii_case(&val))
                        {
                            triggers.push(val);
                        }
                    }
                }
            }
            _ => {}
        }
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

        let mut scan_roots: Vec<(PathBuf, SkillSource)> =
            vec![(self.local_skills_dir(), SkillSource::LocalData)];
        if let Some(ws) = &self.workspace_dir {
            scan_roots.push((ws.join(".gestu-harness").join("skills"), SkillSource::Workspace));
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

    pub fn install_skill(&self, raw_skill_md: &str) -> Result<SkillEntry, String> {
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

    /// Matches enabled skills triggered by `/skill-id` prefix or trigger phrases in `user_text`.
    pub fn match_triggers(&self, user_text: &str) -> Vec<SkillEntry> {
        let lower = user_text.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return Vec::new();
        }
        self.list_skills()
            .into_iter()
            .filter(|skill| {
                if !skill.enabled {
                    return false;
                }
                let slash = format!("/{}", skill.id);
                if lower == slash || lower.starts_with(&format!("{slash} ")) {
                    return true;
                }
                skill
                    .triggers
                    .iter()
                    .any(|t| !t.is_empty() && lower.contains(&t.to_ascii_lowercase()))
            })
            .collect()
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
    fn id(&self) -> &'static str { "skill_list" }
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "List available Gestu skills (bundled, local, and workspace SKILL.md entries).".into(),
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
                .filter(|s| include_disabled || s.enabled)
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
    fn id(&self) -> &'static str { "skill_load" }
    fn effect(&self) -> ToolEffect { ToolEffect::ReadOnly }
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
                "instructions": skill.body,
            })
        })
    }
}

pub fn skill_tools() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(SkillListTool), Arc::new(SkillLoadTool)]
}
