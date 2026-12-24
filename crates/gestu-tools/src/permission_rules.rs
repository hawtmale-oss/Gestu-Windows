//! Layered Enterprise/Project/User permission rule engine with Claude Code rule syntax support.
//!
//! Tier precedence (highest to lowest):
//! 1. **Managed / Admin** (`$GESTU_MANAGED_SETTINGS_PATH` or `%ProgramData%\Gestu\managed-settings.json`)
//! 2. **Project local** (`<ws>\.gestu\settings.local.json`, fallback `<ws>\.claude\settings.local.json`)
//! 3. **Project shared** (`<ws>\.gestu\settings.json`, fallback `<ws>\.claude\settings.json`)
//! 4. **User** (`<data_dir>\settings-policy.json`)
//!
//! Invariants:
//! - Any `deny` rule in ANY tier immediately wins (`PolicyDecision::Deny`).
//! - Managed tier `ask` cannot be weakened by lower tiers.
//! - Within a single tier, `ask` beats `allow`.
//! - An `allow` rule never weakens `SafetyPreset::Safe`, `Total Privacy Mode`, or taint escalation.

use std::path::{Path, PathBuf};

use globset::GlobBuilder;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Ask(String),
    Deny(String),
    Unmatched,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TierRules {
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub ask: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
    #[serde(default)]
    pub allow_managed_hooks_only: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LayeredPermissionPolicy {
    pub managed: Option<TierRules>,
    pub project_local: Option<TierRules>,
    pub project_shared: Option<TierRules>,
    pub user: Option<TierRules>,
}

impl LayeredPermissionPolicy {
    /// Loads all available policy tiers from disk.
    pub fn load(workspace_dir: &Path, data_dir: &Path) -> Self {
        let managed = managed_settings_path().and_then(|p| read_tier_file(&p));
        let project_local = read_tier_file(&workspace_dir.join(".gestu").join("settings.local.json"))
            .or_else(|| read_tier_file(&workspace_dir.join(".claude").join("settings.local.json")));
        let project_shared = read_tier_file(&workspace_dir.join(".gestu").join("settings.json"))
            .or_else(|| read_tier_file(&workspace_dir.join(".claude").join("settings.json")));
        let user = read_tier_file(&data_dir.join("settings-policy.json"));
        Self {
            managed,
            project_local,
            project_shared,
            user,
        }
    }

    pub fn allow_managed_hooks_only(&self) -> bool {
        self.managed
            .as_ref()
            .is_some_and(|m| m.allow_managed_hooks_only)
    }

    pub fn evaluate(&self, tool_name: &str, args: &Value) -> PolicyDecision {
        let tiers: [(&str, Option<&TierRules>); 4] = [
            ("managed", self.managed.as_ref()),
            ("project-local", self.project_local.as_ref()),
            ("project", self.project_shared.as_ref()),
            ("user", self.user.as_ref()),
        ];

        // 1. Deny ALWAYS wins across all tiers.
        for (tier_label, opt) in tiers {
            let Some(rules) = opt else { continue };
            for rule in &rules.deny {
                if rule_matches(rule, tool_name, args) {
                    return PolicyDecision::Deny(format!(
                        "Denied by {tier_label} permission rule '{rule}'."
                    ));
                }
            }
        }

        // 2. Managed `ask` cannot be weakened by lower tiers.
        if let Some(m) = self.managed.as_ref() {
            for rule in &m.ask {
                if rule_matches(rule, tool_name, args) {
                    return PolicyDecision::Ask(format!(
                        "Confirmation required by managed permission rule '{rule}'."
                    ));
                }
            }
        }

        // 3. Remaining tiers in precedence order: `ask` beats `allow` within a tier.
        for (tier_label, opt) in tiers {
            let Some(rules) = opt else { continue };
            if tier_label != "managed" {
                for rule in &rules.ask {
                    if rule_matches(rule, tool_name, args) {
                        return PolicyDecision::Ask(format!(
                            "Confirmation required by {tier_label} permission rule '{rule}'."
                        ));
                    }
                }
            }
            for rule in &rules.allow {
                if rule_matches(rule, tool_name, args) {
                    return PolicyDecision::Allow;
                }
            }
        }

        PolicyDecision::Unmatched
    }
}

pub fn managed_settings_path() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("GESTU_MANAGED_SETTINGS_PATH") {
        let t = custom.trim();
        if !t.is_empty() {
            return Some(PathBuf::from(t));
        }
    }
    let program_data = std::env::var("ProgramData")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| r"C:\ProgramData".to_string());
    Some(PathBuf::from(program_data).join("Gestu").join("managed-settings.json"))
}

fn read_tier_file(path: &Path) -> Option<TierRules> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let obj = val.as_object()?;
    let allow_managed_hooks_only = obj
        .get("allowManagedHooksOnly")
        .or_else(|| obj.get("allow_managed_hooks_only"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let perm_obj = obj.get("permissions").and_then(|v| v.as_object()).unwrap_or(obj);
    let strings = |key: &str| -> Vec<String> {
        perm_obj
            .get(key)
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let rules = TierRules {
        allow: strings("allow"),
        ask: strings("ask"),
        deny: strings("deny"),
        allow_managed_hooks_only,
    };
    if rules.allow.is_empty()
        && rules.ask.is_empty()
        && rules.deny.is_empty()
        && !rules.allow_managed_hooks_only
    {
        return None;
    }
    Some(rules)
}

/// Evaluates whether a single rule (e.g. `"fs_write"`, `"Bash(cargo test:*)"`, `"Read(.env*)"`,
/// `"WebFetch(domain:docs.rs)"`, `"mcp__github__*"`) matches `(tool_name, args)`.
pub fn rule_matches(rule: &str, tool_name: &str, args: &Value) -> bool {
    let trimmed = rule.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (tool_pat, arg_pat) = if let Some(open) = trimmed.find('(')
        && trimmed.ends_with(')')
    {
        (
            trimmed[..open].trim(),
            Some(trimmed[open + 1..trimmed.len() - 1].trim()),
        )
    } else {
        (trimmed, None)
    };

    if !tool_pattern_matches(tool_pat, tool_name) {
        return false;
    }

    let Some(pattern) = arg_pat else {
        return true;
    };
    if pattern.is_empty() || pattern == "*" {
        return true;
    }

    let candidate_values = extract_match_targets(tool_name, args);
    if let Some(domain_pat) = pattern.strip_prefix("domain:") {
        let dp = domain_pat.trim().to_ascii_lowercase();
        return candidate_values.iter().any(|v| {
            let host = extract_host(v);
            glob_match(&dp, &host) || host == dp || host.ends_with(&format!(".{dp}"))
        });
    }

    // Normalize Claude Code `prefix:*` syntax so `"cargo test:*"` matches both `"cargo test"`
    // and `"cargo test --workspace"`.
    if let Some(prefix) = pattern.strip_suffix(":*") {
        let p = prefix.trim().to_ascii_lowercase();
        return candidate_values.iter().any(|v| {
            let vl = v.trim().to_ascii_lowercase();
            vl == p || vl.starts_with(&format!("{p} ")) || vl.starts_with(&format!("{p}\t"))
        });
    }

    let normalized_pat = pattern.replace('\\', "/");
    candidate_values.iter().any(|v| {
        let norm = v.replace('\\', "/");
        glob_match(&normalized_pat, &norm)
            || norm
                .rsplit('/')
                .next()
                .is_some_and(|base| glob_match(&normalized_pat, base))
    })
}

fn tool_pattern_matches(pattern: &str, tool_name: &str) -> bool {
    let p = pattern.trim().to_ascii_lowercase();
    let t = tool_name.trim().to_ascii_lowercase();
    if p == "*" || p == t {
        return true;
    }
    // Map Claude Code tool names to Gestu canonical tool IDs.
    let alias_hit = match p.as_str() {
        "bash" | "powershell" | "shell" => matches!(t.as_str(), "execute_shell_command" | "bg_start"),
        "read" => matches!(t.as_str(), "fs_read" | "doc_inspect"),
        "edit" | "write" => matches!(t.as_str(), "fs_edit" | "fs_write" | "apply_patch"),
        "grep" => t == "fs_search",
        "glob" => t == "fs_list",
        "webfetch" => t == "web_fetch",
        "websearch" => t == "web_search",
        _ => {
            if let Some(rest) = p.strip_prefix("mcp__") {
                let converted = format!("mcp_{}", rest.replace("__", "_"));
                glob_match(&converted, &t)
            } else {
                glob_match(&p, &t)
            }
        }
    };
    alias_hit
}

fn extract_match_targets(tool_name: &str, args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let lower = tool_name.trim().to_ascii_lowercase();
    let push_key = |out: &mut Vec<String>, k: &str| {
        if let Some(s) = args.get(k).and_then(|v| v.as_str()) {
            let t = s.trim();
            if !t.is_empty() {
                out.push(t.to_string());
            }
        }
    };
    if matches!(lower.as_str(), "execute_shell_command" | "bg_start") {
        push_key(&mut out, "command");
    } else if matches!(
        lower.as_str(),
        "fs_read" | "fs_write" | "fs_edit" | "fs_delete" | "fs_stat" | "fs_mkdir" | "doc_inspect"
    ) {
        push_key(&mut out, "path");
    } else if matches!(lower.as_str(), "fs_move" | "fs_copy") {
        push_key(&mut out, "from");
        push_key(&mut out, "to");
        push_key(&mut out, "source");
        push_key(&mut out, "destination");
    } else if lower == "apply_patch" {
        if let Some(patch) = args.get("patch").and_then(|v| v.as_str()) {
            for line in patch.lines() {
                let l = line.trim();
                for prefix in [
                    "*** Add File: ",
                    "*** Update File: ",
                    "*** Delete File: ",
                    "*** Move to: ",
                ] {
                    if let Some(rest) = l.strip_prefix(prefix) {
                        out.push(rest.trim().to_string());
                    }
                }
            }
        }
    } else if matches!(lower.as_str(), "web_fetch" | "browser_navigate") {
        push_key(&mut out, "url");
    } else if lower == "web_search" {
        push_key(&mut out, "query");
    } else if matches!(lower.as_str(), "send_email" | "reply_email") {
        push_key(&mut out, "to");
    } else {
        out.push(args.to_string());
    }
    out
}

fn extract_host(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_else(|| raw.trim().to_ascii_lowercase())
}

fn glob_match(pattern: &str, text: &str) -> bool {
    GlobBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .ok()
        .is_some_and(|g| g.compile_matcher().is_match(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deny_wins_over_lower_and_same_tier_allow() {
        let policy = LayeredPermissionPolicy {
            managed: Some(TierRules {
                deny: vec!["Read(.env*)".into()],
                allow_managed_hooks_only: true,
                ..Default::default()
            }),
            project_local: Some(TierRules {
                allow: vec!["Read(*)".into(), "Bash(cargo test:*)".into()],
                ..Default::default()
            }),
            project_shared: None,
            user: None,
        };
        assert!(policy.allow_managed_hooks_only());
        assert!(matches!(
            policy.evaluate("fs_read", &json!({"path": "C:\\repo\\.env.local"})),
            PolicyDecision::Deny(_)
        ));
        assert_eq!(
            policy.evaluate("execute_shell_command", &json!({"command": "cargo test --lib"})),
            PolicyDecision::Allow
        );
        assert_eq!(
            policy.evaluate("execute_shell_command", &json!({"command": "cargo test"})),
            PolicyDecision::Allow
        );
        assert_eq!(
            policy.evaluate("execute_shell_command", &json!({"command": "cargo publish"})),
            PolicyDecision::Unmatched
        );
    }

    #[test]
    fn managed_ask_cannot_be_weakened_by_project_allow() {
        let policy = LayeredPermissionPolicy {
            managed: Some(TierRules {
                ask: vec!["WebFetch(domain:*.example.com)".into()],
                ..Default::default()
            }),
            project_local: Some(TierRules {
                allow: vec!["WebFetch(*)".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(matches!(
            policy.evaluate("web_fetch", &json!({"url": "https://api.example.com/data"})),
            PolicyDecision::Ask(_)
        ));
    }

    #[test]
    fn mcp_wildcard_and_patch_paths_match() {
        let policy = LayeredPermissionPolicy {
            project_shared: Some(TierRules {
                deny: vec!["mcp__github__delete_*".into(), "Edit(secrets/**)".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(matches!(
            policy.evaluate("mcp_github_delete_repo", &json!({})),
            PolicyDecision::Deny(_)
        ));
        assert!(matches!(
            policy.evaluate(
                "apply_patch",
                &json!({"patch": "*** Begin Patch\n*** Update File: secrets/key.pem\n*** End Patch"})
            ),
            PolicyDecision::Deny(_)
        ));
    }
}
