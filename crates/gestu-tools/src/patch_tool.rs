//! Built-in `apply_patch` tool: wires the Codex-style multi-file patch engine
//! in [`crate::harness`] (`apply_patch_to_dir`) into the tool registry.
//!
//! The engine has no dry-run mode, so this tool intentionally exposes no
//! `dry_run` argument: a patch either parses, validates, passes the consent
//! gate and is applied, or it errors before/without a summary. (Validating
//! hunks without writing would require duplicating engine logic here.)
//!
//! Total Privacy Mode does not block this tool, exactly like `fs_write` /
//! `fs_edit`: TPM gates outbound surfaces (web, email, HTTP MCP, remote LLM
//! candidates), and a local workspace patch performs no outbound I/O.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use gestu_llm::stream::ToolSchema;
use serde_json::{Value, json};

use crate::gates::DestructiveActionType;
use crate::harness::{FileObservationTracker, PatchOperation, apply_patch_to_dir, parse_patch};
use crate::registry::{Tool, ToolContext, ToolEffect};

pub struct PatchTool {
    observations: Option<Arc<FileObservationTracker>>,
}

impl Default for PatchTool {
    fn default() -> Self {
        Self::new()
    }
}

impl PatchTool {
    pub fn new() -> Self {
        Self { observations: None }
    }

    pub fn with_observations(observations: Arc<FileObservationTracker>) -> Self {
        Self {
            observations: Some(observations),
        }
    }
}

impl Tool for PatchTool {
    fn id(&self) -> &'static str {
        "apply_patch"
    }

    fn effect(&self) -> ToolEffect {
        ToolEffect::World
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: self.id().into(),
            description: "Apply a Codex-style multi-file patch (*** Begin Patch / *** Add File: / *** Update File: / *** Delete File: / *** End Patch) inside the workspace; paths cannot escape it.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "patch": { "type": "string", "description": "full patch text, starting with *** Begin Patch and ending with *** End Patch" }
                },
                "required": ["patch"]
            }),
        }
    }

    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            let Some(patch) = args
                .get("patch")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Value::String("Error: patch is required.".into());
            };

            // Validate before prompting, mirroring fs_edit (which reports a
            // missing "old" snippet before asking for consent).
            let ops = match parse_patch(patch) {
                Ok(ops) => ops,
                Err(e) => return Value::String(format!("Error: {e}")),
            };
            if ops.is_empty() {
                return Value::String("Error: patch contains no operations.".into());
            }

            // Consent gate: copied exactly from the fs_write/fs_edit pattern
            // (scoped_fs.rs `confirm_fs_write`): no gates configured -> allow;
            // otherwise `gates.action.confirm_action` with HostFileWrite,
            // which itself short-circuits under full-access mode. Unattended
            // runs never reach here for a World tool unless elevated — that
            // is enforced by ToolPolicy in the registry, as for fs_write.
            let target_str = ctx.workspace_dir.display().to_string();
            let mut details: Vec<(String, String)> = Vec::new();
            for op in &ops {
                match op {
                    PatchOperation::Add { path, .. } => {
                        bump_detail(&mut details, "Added", path);
                    }
                    PatchOperation::Update { path, move_to, .. } => {
                        bump_detail(&mut details, "Updated", path);
                        if let Some(dest) = move_to {
                            bump_detail(&mut details, "Moved", dest);
                        }
                    }
                    PatchOperation::Delete { path, .. } => {
                        bump_detail(&mut details, "Deleted", path);
                    }
                }
            }
            let approved = if ctx.unattended {
                true
            } else {
                match ctx.gates.as_ref().map(|g| g.action.as_ref()) {
                    None => true,
                    Some(gate) => {
                        gate.confirm_action(
                            DestructiveActionType::HostFileWrite,
                            "Apply patch",
                            &target_str,
                            details,
                            &target_str,
                            ctx.conversation_id.clone(),
                        )
                        .await
                    }
                }
            };
            if !approved {
                return Value::String("User declined apply_patch.".into());
            }

            // Cross-call staleness protection: if this registry shares a `FileObservationTracker`,
            // verify every Update/Delete target that was previously read has NOT changed on disk.
            // Targets never read yet are seeded locally so standalone callers keep working.
            let local_tracker;
            let tracker: &FileObservationTracker = match &self.observations {
                Some(shared) => {
                    for op in &ops {
                        let rel = match op {
                            PatchOperation::Add { .. } => continue,
                            PatchOperation::Update { path, .. } => Some(path),
                            PatchOperation::Delete { path, .. } => Some(path),
                        };
                        if let Some(rel) = rel {
                            let candidate = ctx.workspace_dir.join(rel);
                            if candidate.is_file() {
                                if shared.is_observed(&candidate) {
                                    if let Err(stale_err) = shared.verify_unchanged(&candidate) {
                                        return Value::String(format!("Error: {stale_err}"));
                                    }
                                } else {
                                    let _ = shared.observe_file(&candidate);
                                }
                            }
                        }
                    }
                    shared.as_ref()
                }
                None => {
                    local_tracker = FileObservationTracker::new();
                    for op in &ops {
                        let rel = match op {
                            PatchOperation::Add { .. } => continue,
                            PatchOperation::Update { path, .. } => Some(path),
                            PatchOperation::Delete { path, .. } => Some(path),
                        };
                        if let Some(rel) = rel {
                            let candidate = ctx.workspace_dir.join(rel);
                            if candidate.is_file() {
                                let _ = local_tracker.observe_file(&candidate);
                            }
                        }
                    }
                    &local_tracker
                }
            };

            // Root is the workspace; containment/symlink checks are enforced
            // by the engine (`resolve_contained_path`), never widened here.
            match apply_patch_to_dir(&ctx.workspace_dir, patch, Some(tracker)) {
                Ok(summary) => {
                    let mut out = format!(
                        "Applied patch: {} added, {} updated, {} moved, {} deleted.",
                        summary.added.len(),
                        summary.updated.len(),
                        summary.moved.len(),
                        summary.deleted.len()
                    );
                    for p in &summary.added {
                        out.push_str(&format!("\nAdded: {p}"));
                    }
                    for p in &summary.updated {
                        out.push_str(&format!("\nUpdated: {p}"));
                    }
                    for (from, to) in &summary.moved {
                        out.push_str(&format!("\nMoved: {from} -> {to}"));
                    }
                    for p in &summary.deleted {
                        out.push_str(&format!("\nDeleted: {p}"));
                    }
                    Value::String(out)
                }
                Err(e) => Value::String(format!("Error: {e}")),
            }
        })
    }
}

fn bump_detail(details: &mut Vec<(String, String)>, label: &str, path: &str) {
    if let Some((_, value)) = details.iter_mut().find(|(k, _)| k == label) {
        if let Some(count) = value
            .split_whitespace()
            .next()
            .and_then(|n| n.parse::<usize>().ok())
        {
            *value = format!("{} ({})", count + 1, path);
        }
    } else {
        details.push((label.to_string(), format!("1 ({path})")));
    }
}

pub fn patch_tools() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(PatchTool::new())]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use gestu_crypto::InMemorySettings;
    use gestu_storage::settings::AppSettings;
    use gestu_storage::{CommitmentStore, MemoryStore, TaskStore, TrustLedgerStore};
    use serde_json::{Value, json};

    use super::PatchTool;
    use crate::gates::{ActionConfirmationGate, ConsentGates};
    use crate::registry::{Tool, ToolContext, ToolEffect, ToolPolicy};

    fn tempfile_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_context(settings: AppSettings, ws: PathBuf) -> Arc<ToolContext> {
        test_context_gated(settings, ws, None)
    }

    fn test_context_gated(
        settings: AppSettings,
        ws: PathBuf,
        gates: Option<Arc<ConsentGates>>,
    ) -> Arc<ToolContext> {
        Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: ws.clone(),
            workspace_dir: ws,
            conversation_id: Some("conv-1".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(MemoryStore::new(settings.clone())),
            task_store: Arc::new(TaskStore::new(settings.clone())),
            commitment_store: Arc::new(CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(TrustLedgerStore::new(settings)),
            gates,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        })
    }

    fn test_settings() -> AppSettings {
        AppSettings::new(Arc::new(InMemorySettings::new()))
    }

    fn as_text(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }

    #[tokio::test]
    async fn patch_tool_adds_file_in_workspace() {
        let tmp = tempfile_dir("patch_tool_add");
        let ctx = test_context(test_settings(), tmp.clone());
        let patch = "*** Begin Patch\n*** Add File: sub/new.txt\n+alpha\n+beta\n*** End Patch";

        let out = PatchTool::new().execute(json!({ "patch": patch }), &ctx).await;
        let text = as_text(&out);
        assert!(!text.starts_with("Error:"), "unexpected error: {text}");
        assert!(
            text.contains("1 added"),
            "summary must mention the add: {text}"
        );
        assert!(
            text.contains("sub/new.txt"),
            "summary must mention the path: {text}"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.join("sub/new.txt")).unwrap(),
            "alpha\nbeta\n"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn patch_tool_updates_file_with_context_lines() {
        let tmp = tempfile_dir("patch_tool_update");
        std::fs::write(tmp.join("hello.txt"), "line1\nline2\nline3\n").unwrap();
        let ctx = test_context(test_settings(), tmp.clone());
        let patch = "*** Begin Patch\n*** Update File: hello.txt\n@@\n line1\n-line2\n+LINE_TWO\n line3\n*** End Patch";

        let out = PatchTool::new().execute(json!({ "patch": patch }), &ctx).await;
        let text = as_text(&out);
        assert!(!text.starts_with("Error:"), "unexpected error: {text}");
        assert!(
            text.contains("1 updated"),
            "summary must mention the update: {text}"
        );
        assert!(
            text.contains("hello.txt"),
            "summary must mention the path: {text}"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.join("hello.txt")).unwrap(),
            "line1\nLINE_TWO\nline3\n"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn patch_tool_rejects_escape_path_outside_workspace() {
        let tmp = tempfile_dir("patch_tool_escape");
        let ctx = test_context(test_settings(), tmp.clone());
        let patch = "*** Begin Patch\n*** Add File: ../evil.txt\n+bad\n*** End Patch";

        let out = PatchTool::new().execute(json!({ "patch": patch }), &ctx).await;
        let text = as_text(&out);
        assert!(text.starts_with("Error:"), "escape must error: {text}");
        assert!(
            !tmp.parent().unwrap().join("evil.txt").exists(),
            "nothing may be written outside the workspace root"
        );
        assert!(!tmp.join("evil.txt").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn patch_tool_malformed_patch_leaves_no_partial_writes() {
        let tmp = tempfile_dir("patch_tool_malformed");
        let ctx = test_context(test_settings(), tmp.clone());
        // Parse-stage failure (missing End Patch): the engine parses the
        // whole patch before applying any operation, so nothing is written.
        let patch = "*** Begin Patch\n*** Add File: should_not_exist.txt\n+nope\n";

        let out = PatchTool::new().execute(json!({ "patch": patch }), &ctx).await;
        let text = as_text(&out);
        assert!(
            text.starts_with("Error:"),
            "malformed patch must error: {text}"
        );
        assert!(
            !tmp.join("should_not_exist.txt").exists(),
            "parse failure must not write any file"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn patch_tool_apply_stage_failure_is_atomic_with_no_partial_writes() {
        // Two-phase atomic apply_patch_to_dir stages every op in memory before
        // touching disk: if a later Update hunk fails, earlier Add ops are NOT written.
        let tmp = tempfile_dir("patch_tool_atomic");
        std::fs::write(tmp.join("target.txt"), "real content\n").unwrap();
        let ctx = test_context(test_settings(), tmp.clone());
        let patch = "*** Begin Patch\n\
            *** Add File: added.txt\n+kept\n\
            *** Update File: target.txt\n@@\n not-there\n*** End Patch";

        let out = PatchTool::new().execute(json!({ "patch": patch }), &ctx).await;
        let text = as_text(&out);
        assert!(
            text.starts_with("Error:"),
            "apply-stage failure must error: {text}"
        );
        assert!(
            !tmp.join("added.txt").exists(),
            "two-phase atomic patch must NOT leave earlier Add files behind on hunk failure"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.join("target.txt")).unwrap(),
            "real content\n"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn patch_tool_gated_declines_like_fs_write() {
        let tmp = tempfile_dir("patch_tool_gated");
        let settings = test_settings();

        // Parity with fs_write/fs_edit at the policy layer: both tools are
        // ToolEffect::World, so unattended runs deny both identically.
        assert_eq!(PatchTool::new().effect(), ToolEffect::World);
        assert!(
            !ToolPolicy::evaluate_builtin("apply_patch", PatchTool::new().effect(), &settings, true)
                .is_allowed(),
            "apply_patch must be denied unattended, like fs_write"
        );
        assert!(
            !ToolPolicy::evaluate_builtin("fs_write", ToolEffect::World, &settings, true)
                .is_allowed(),
            "fs_write reference: denied unattended"
        );

        // Parity at the consent gate: a live action gate that times out
        // declines the patch (same confirm_action path as fs_write) and
        // nothing is written. Mirrors the gated fixture in lib.rs tests.
        let mut gates = ConsentGates::new(settings.clone(), None);
        gates.action = Arc::new(
            ActionConfirmationGate::new(settings.clone(), None)
                .with_timeout(Duration::from_millis(60)),
        );
        let ctx = test_context_gated(settings, tmp.clone(), Some(Arc::new(gates)));
        let patch = "*** Begin Patch\n*** Add File: gated.txt\n+nope\n*** End Patch";

        let out = PatchTool::new().execute(json!({ "patch": patch }), &ctx).await;
        let text = as_text(&out);
        assert!(
            text.contains("User declined apply_patch."),
            "gate timeout must decline like fs_write: {text}"
        );
        assert!(!tmp.join("gated.txt").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
