//! S2b — preset-scoped dispatch enforcement (safe dispatch v0).
//!
//! A *dispatch* is one [`WorkTask`](gestu_storage::models::WorkTask) run by
//! the app against a single worktree root under a
//! [`SafetyPreset`](gestu_storage::models::SafetyPreset). This module is the
//! enforcement seam between the preset and the tool runtime:
//!
//! * [`enforce_tool`] — pure predicate: may `tool_id` (with its declared
//!   [`ToolEffect`]) run under this [`DispatchScope`]?
//! * [`ScopedExecutor<E>`] — a `ToolExecutor` wrapper (same shape as
//!   `UnattendedToolPolicy<E>` in `gestu-win/src/scheduler.rs`) that denies
//!   preset-forbidden tools **before** the inner executor runs, and filters
//!   them out of `tool_schemas()` so the model never sees them (schema /
//!   invoke parity — both surfaces the engine consults, see
//!   `gestu-llm` engine `run_turn_with_options`).
//! * [`scoped_policy`] — constructor shorthand for wrapping an executor.
//!
//! The outer executor also scopes catalog construction and discovery so a
//! helper cannot enumerate or load a tool the dispatch would refuse.
//!
//! # Preset matrix (v0)
//!
//! Predicates are read conjunctively, per `SafetyPreset` docs in
//! `gestu-storage/src/models.rs`: unattended work requires
//! `allows_unattended() && allows_<capability>()`.
//!
//! | preset     | attended (interactive entry)                       | unattended |
//! |------------|------------------------------------------------------|------------|
//! | Safe       | Deny every `World` tool + shell/desktop/network ids (incl. `ReadOnly`-effect `web_fetch`/`web_search`); allow reads, memory, notes, and the scheduler's benign world allowlist. | As attended, plus `LocalState` writes denied (Safe never writes unattended). |
//! | Standard   | Allow all at this layer — existing consent gates still prompt for edits/shell/network. | Allow in-root file edits + benign allowlist + `LocalState`; deny shell, desktop, network, email mutation, `open_url`, `fs_delete`, and any other `World` tool. |
//! | FullAccess | Allow all (gates still apply). | Deny reminder changes. |
//!
//! Tool-id classification reuses the existing taxonomies rather than
//! inventing new ones: category lists mirror `ToolPolicy::evaluate_*` in
//! `registry.rs` and `is_unattended_blocked_tool` /
//! `is_unattended_safe_world_tool` in `gestu-win/src/scheduler.rs`
//! (gestu-tools cannot depend on gestu-win, so the small lists are repeated
//! here with this note as the cross-reference).
//!
//! # Scope / depth limits (v0, documented gaps)
//!
//! * **Root confinement is not path-checked here.** [`enforce_tool`] is a
//!   tool-id/effect predicate. Filesystem confinement to `scope.root` comes
//!   from the per-dispatch registry built with
//!   `ToolRegistry::with_context` (S0 F3: scoped-fs tools are re-rooted to
//!   `ctx.workspace_dir`, shell cwd follows it). Callers must build the
//!   registry for `scope.root` — `AppController::run_dispatch` does.
//! * **Depth ≤ 1 (enforced).** Dispatch-as-a-tool ids (`dispatch` /
//!   `run_dispatch`) are denied at `scope.depth >= 1` in [`enforce_tool`]
//!   (independent of preset), and [`DispatchScope::child_scope`] refuses to
//!   nest past depth 1. At depth 0 these ids keep the ordinary preset-matrix
//!   behaviour (they are not registered tools today).
//! * **No mid-turn token budget.** The engine has no token-budget hook yet;
//!   wallclock is the v0 budget (enforced by the caller via `TurnRuntime`
//!   cancel). See `run_dispatch` in `gestu-app`.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use gestu_llm::engine::{ToolExecutionOutput, ToolExecutor};
use gestu_llm::stream::ToolSchema;
use gestu_storage::models::{SafetyPreset, ToolCallRecord};
use serde_json::json;

use crate::registry::{ToolEffect, resolve_tool_alias};

tokio::task_local! {
    static DISCOVERY_SCOPE: DispatchScope;
}

pub(crate) fn visible(id: &str, effect: ToolEffect) -> bool {
    DISCOVERY_SCOPE
        .try_with(|scope| enforce_tool(scope, id, effect).is_ok())
        .unwrap_or(true)
}

impl DispatchScope {
    pub fn with_catalog<T>(&self, f: impl FnOnce() -> T) -> T {
        DISCOVERY_SCOPE.sync_scope(self.clone(), f)
    }
}

/// The preset-scoped envelope one dispatch turn runs inside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchScope {
    /// User's safety preset for this dispatch (task override or settings default).
    pub preset: SafetyPreset,
    /// Worktree root the turn is confined to (registry is built for this root).
    pub root: PathBuf,
    /// Wallclock budget in seconds; `0` means "no dispatch-imposed limit"
    /// (the caller's timer simply never fires a cancel for budget expiry).
    pub max_wallclock_s: u64,
    /// `true` when no human is present to answer consent gates.
    pub unattended: bool,
    /// Dispatch nesting depth: `0` for a top-level dispatch, `1` for a
    /// dispatch started from inside one. [`DispatchScope::child_scope`]
    /// refuses to create a scope deeper than 1, and [`enforce_tool`] denies
    /// dispatch-as-a-tool ids at depth ≥ 1.
    pub depth: u32,
    /// Explicit opt-in granting PowerShell (`execute_shell_command`, `bg_start`, `bg_stop`)
    /// inside an otherwise restricted preset (e.g., `readonly` subagents when the user enabled
    /// Full Access or `worktree`/`shell` subagents running tests and diagnostics), while keeping
    /// file-write restrictions and the `depth >= 1` recursion guard intact.
    pub allow_shell: bool,
    /// Explicit opt-in granting `browser_*` tools inside a subagent running with its own
    /// isolated WebView2 profile so it can browse without affecting the user's active tab/cookies.
    pub allow_browser: bool,
}

impl DispatchScope {
    /// Interactive (attended) scope — the `run_dispatch` entry point in v0.
    pub fn attended(preset: SafetyPreset, root: PathBuf, max_wallclock_s: u64) -> Self {
        Self {
            preset,
            root,
            max_wallclock_s,
            unattended: false,
            depth: 0,
            allow_shell: false,
            allow_browser: false,
        }
    }

    /// Scope for a dispatch nested inside this one: same preset/root/
    /// budget/attendedness, `depth + 1`. Errs when already at depth ≥ 1 —
    /// dispatches never nest deeper than one level.
    pub fn child_scope(&self) -> Result<DispatchScope, String> {
        if self.depth >= 1 {
            return Err("Nested dispatches aren't allowed.".to_string());
        }
        let mut child = self.clone();
        child.depth += 1;
        Ok(child)
    }
}

/// Team collaboration tools (`depth >= 1` siblings stay isolated from spawning, host GUI,
/// email, and persona controls, while still collaborating via peer messaging and the team board).
fn is_team_tool(canonical: &str) -> bool {
    matches!(
        canonical,
        "team_send_message"
            | "send_message"
            | "team_inbox"
            | "team_task_create"
            | "team_task_list"
            | "team_task_claim"
            | "team_task_update"
    )
}

/// Dispatch-as-a-tool ids: denied at nested depth (see [`enforce_tool`]).
fn is_dispatch_tool(canonical: &str) -> bool {
    matches!(
        canonical,
        "dispatch"
            | "run_dispatch"
            | "subagent"
            | "subagent_spawn"
            | "subagent_status"
            | "subagent_message"
            | "subagent_list"
            | "subagent_kill"
    )
}

/// Shell tools (deny by id: shell is `World` today, but the id check keeps
/// the denial layman-clear and robust to effect reclassification).
fn is_shell_tool(canonical: &str) -> bool {
    matches!(canonical, "execute_shell_command" | "bg_start" | "bg_stop")
}

/// Desktop GUI control & screen automation (`ToolPolicy::evaluate_builtin`
/// treats every `desktop_*` id the same way). Note some `desktop_*` tools
/// are `ReadOnly` effect (`desktop_observe`, screenshot, active window, list
/// windows, UI tree, clipboard read) — denied by id, not effect, under Safe /
/// unattended-Standard, while `desktop_act`, `desktop_window`,
/// `desktop_launch_app`, and `desktop_clipboard_write` are `World`.
fn is_desktop_tool(canonical: &str) -> bool {
    canonical.starts_with("desktop_")
}

/// Network & built-in browser tools. `web_fetch` / `web_search` and read-only `browser_*`
/// tools are declared `ReadOnly` effect, so effect alone would let them through under Safe —
/// the preset matrix denies them by id (Safe: entirely; Standard: unattended only).
fn is_network_tool(canonical: &str) -> bool {
    matches!(canonical, "web_fetch" | "web_search") || canonical.starts_with("browser_")
}

/// File-edit tools: content/structure mutations the scoped-fs layer confines
/// to the dispatch root. `fs_delete` is deliberately *not* in this set —
/// unattended Standard may not silently delete (mirrors the scheduler's
/// blocked list); attended Standard still reaches it through the gates.
fn is_file_edit_tool(canonical: &str) -> bool {
    matches!(
        canonical,
        "fs_write"
            | "fs_edit"
            | "fs_mkdir"
            | "fs_move"
            | "apply_patch"
            | "doc_create_xlsx"
            | "doc_create_docx"
            | "doc_pdf"
    )
}

/// World tools the scheduler already deems safe unattended
/// (`is_unattended_safe_world_tool` in `gestu-win/src/scheduler.rs`):
/// user-visible notifications and ordinary agent tasks. These
/// are the one documented exception to Safe's "deny every World tool" —
/// they change no files and reach nobody off-device.
fn is_benign_world_tool(canonical: &str) -> bool {
    matches!(canonical, "send_notification" | "schedule_task")
}

/// Canonical tool id for every dispatch decision: trimmed, ASCII-lowercased,
/// then alias-resolved (`fetch_url` → `web_fetch`). The registry itself
/// matches ids case-sensitively today, but this wrapper is the enforcement
/// seam for any `ToolExecutor`, so denial must not depend on the model's
/// casing/whitespace spelling (F4 attack 1).
fn canonicalize_tool_id(tool_id: &str) -> String {
    resolve_tool_alias(tool_id.trim().to_ascii_lowercase().as_str()).to_string()
}

/// Built-in `LocalState` tools (memory/notes writes). The `ToolExecutor`
/// seam exposes only `is_write_tool` (World vs not), so without this list
/// `LocalState` tools would read as `ReadOnly` through [`ScopedExecutor`]
/// and Safe-unattended would silently allow memory writes (F4 attack 2).
/// A future built-in `LocalState` tool must be added here to keep the
/// Safe-unattended denial; unknown tools still derive `ReadOnly` (see
/// [`ScopedExecutor::effect_for`]).
fn is_local_state_tool(canonical: &str) -> bool {
    matches!(
        canonical,
        "memory_store"
            | "memory_learn"
            | "memory_reinforce"
            | "memory_forget"
            | "memory_log"
            | "update_notes"
            | "todo_write"
    )
}

/// Human-readable category for deny messages, so the error a user/model
/// sees says *what kind* of thing was refused, not just a tool id.
fn category_label(canonical: &str, effect: ToolEffect) -> &'static str {
    if is_dispatch_tool(canonical) {
        "start a nested dispatch"
    } else if is_shell_tool(canonical) {
        "run commands"
    } else if matches!(
        canonical,
        "desktop_clipboard_read" | "desktop_clipboard_write"
    ) {
        "access the clipboard"
    } else if is_desktop_tool(canonical) {
        "control the screen"
    } else if is_network_tool(canonical) {
        "use the internet"
    } else if is_file_edit_tool(canonical) || canonical == "fs_delete" {
        "change files"
    } else if matches!(
        canonical,
        "send_email"
            | "delete_email"
            | "setup_email"
            | "reply_email"
            | "move_email"
            | "mark_email_read"
    ) {
        "handle email"
    } else if effect == ToolEffect::World {
        "make changes outside the workspace"
    } else {
        "do that unattended"
    }
}

fn deny(scope: &DispatchScope, canonical: &str, effect: ToolEffect, why: &str) -> String {
    format!(
        "Blocked by the {} safety preset ({}): '{}' ({}) is not allowed — {}. \
         Nothing was run. Try a read-only tool, or ask the user to raise the preset.",
        scope.preset.id(),
        scope.preset.layman_summary(),
        canonical,
        category_label(canonical, effect),
        why,
    )
}

/// Pure preset predicate: may `tool_id` with declared `effect` execute
/// under `scope`? Returns `Err(layman-clear reason)` on denial.
///
/// This is the single decision point used by both [`ScopedExecutor`]
/// surfaces (`tool_schemas` filtering and invoke denial), so schema and
/// invoke can never disagree.
pub fn enforce_tool(
    scope: &DispatchScope,
    tool_id: &str,
    effect: ToolEffect,
) -> Result<(), String> {
    let canonical_owned = canonicalize_tool_id(tool_id);
    let canonical = canonical_owned.as_str();
    let preset = scope.preset;

    let reminder_write = crate::registry::ToolPolicy::is_commitment_write(canonical);
    if (scope.unattended || scope.depth >= 1)
        && crate::registry::ToolPolicy::attended_only(canonical)
    {
        return Err(deny(
            scope,
            canonical,
            effect,
            "Only the user can request this directly.",
        ));
    }
    if scope.unattended && reminder_write {
        return Err("Reminder changes require interactive confirmation.".into());
    }

    // Depth-1 sibling team coordination tools are explicitly allowed across all presets
    // (including Safe/readonly unattended subagents) without allowing recursive spawning.
    if is_team_tool(canonical) {
        return Ok(());
    }

    // Depth rule, independent of preset (checked before the FullAccess
    // allow-all below): a dispatch running inside a dispatch may not start
    // another one. At depth 0 these ids fall through to the ordinary
    // preset matrix exactly as before.
    if scope.depth >= 1 && is_dispatch_tool(canonical) {
        return Err(deny(
            scope,
            canonical,
            effect,
            "Nested dispatches aren't allowed.",
        ));
    }

    // Subagent isolation guardrail (depth >= 1): even when the parent is in Full Access,
    // subagents must never silently hijack host desktop GUI, external email, soul/persona,
    // scheduled tasks, or system audio controls.
    if scope.depth >= 1
        && (is_desktop_tool(canonical)
            || matches!(
                canonical,
                "send_email"
                    | "delete_email"
                    | "setup_email"
                    | "update_soul"
                    | "cancel_task"
                    | "set_volume"
                    | "open_url"
            ))
    {
        return Err(deny(
            scope,
            canonical,
            effect,
            "Subagents are isolated from host desktop GUI, email mutations, persona, and system controls.",
        ));
    }

    // Subagent browser opt-in: allow `browser_*` when the subagent has an isolated browser profile.
    if scope.depth >= 1 && canonical.starts_with("browser_") {
        if scope.allow_browser {
            return Ok(());
        }
        return Err(deny(
            scope,
            canonical,
            effect,
            "Subagent does not have an isolated browser profile enabled.",
        ));
    }

    // FullAccess allows the remaining tools subject to registry policy and consent.
    if preset == SafetyPreset::FullAccess {
        return Ok(());
    }

    // Explicit shell opt-in (e.g., subagents in readonly/worktree/shell mode):
    // - In Safe (readonly subagent), allow ONLY `execute_shell_command` (which PowerShellTool
    //   strictly pins to `SandboxMode::ReadOnly` with network disabled); keep `bg_start`/`bg_stop` blocked.
    // - In Standard (worktree/shell subagent), allow `execute_shell_command`, `bg_start`, `bg_stop`.
    if scope.allow_shell && is_shell_tool(canonical) {
        if preset == SafetyPreset::Safe && canonical != "execute_shell_command" {
            return Err(deny(
                scope,
                canonical,
                effect,
                "Read-only subagents cannot launch persistent background shell processes.",
            ));
        }
        return Ok(());
    }

    if preset == SafetyPreset::Safe {
        // Safe: look-and-suggest only, attended or not.
        if (is_benign_world_tool(canonical) || reminder_write) && effect == ToolEffect::World {
            // Local notifications, tasks and confirmed reminders. Safe never
            // writes unattended (conjunctive predicate:
            // allows_unattended() == false).
            if scope.unattended {
                return Err(deny(
                    scope,
                    canonical,
                    effect,
                    "Safe preset never acts unattended",
                ));
            }
            return Ok(());
        }
        if effect == ToolEffect::World
            || is_shell_tool(canonical)
            || is_desktop_tool(canonical)
            || is_network_tool(canonical)
        {
            return Err(deny(
                scope,
                canonical,
                effect,
                "Safe preset is look-and-suggest only — it never changes files, runs commands, or uses the internet",
            ));
        }
        if scope.unattended && effect == ToolEffect::LocalState {
            return Err(deny(
                scope,
                canonical,
                effect,
                "Safe preset never writes unattended",
            ));
        }
        return Ok(());
    }

    // Standard.
    debug_assert_eq!(preset, SafetyPreset::Standard);
    if !scope.unattended {
        // Attended: edits, shell and network proceed through the existing
        // consent-gate flow unchanged; the dispatch layer adds no denial.
        return Ok(());
    }
    // Standard unattended (conjunctive: allows_unattended() &&
    // allows_file_edits(); NOT allows_shell()/allows_network()).
    if is_shell_tool(canonical)
        || is_desktop_tool(canonical)
        || is_network_tool(canonical)
        || matches!(
            canonical,
            "send_email"
                | "delete_email"
                | "setup_email"
                | "reply_email"
                | "move_email"
                | "mark_email_read"
                | "open_url"
        )
    {
        return Err(deny(
            scope,
            canonical,
            effect,
            "nobody is here to approve it — unattended Standard runs only edit files inside the picked folder",
        ));
    }
    if effect == ToolEffect::World
        && !is_file_edit_tool(canonical)
        && !is_benign_world_tool(canonical)
    {
        // Covers fs_delete, cancel_task, update_soul, promote_learning,
        // device controls, unknown/future World tools (fail closed).
        return Err(deny(
            scope,
            canonical,
            effect,
            "nobody is here to approve it — unattended Standard runs only edit files inside the picked folder",
        ));
    }
    Ok(())
}

/// Convenience constructor: wrap `inner` in the preset-scoped policy
/// executor. (Seam choice documented at module level: wrapper, not a
/// registry policy hook — `registry.rs` exposes no injectable policy.)
pub fn scoped_policy<E: ToolExecutor>(inner: E, scope: DispatchScope) -> ScopedExecutor<E> {
    ScopedExecutor::new(inner, scope)
}

/// `ToolExecutor` wrapper that enforces a [`DispatchScope`] preset.
///
/// Denial happens *before* inner execution in both engine-facing surfaces:
/// `tool_schemas()` omits denied tools, and `execute_tool` returns a
/// `policy_denied` failure (same JSON shape as the registry's own policy
/// denial) without touching the inner executor.
///
/// Effect derivation: `ToolExecutor` exposes only `is_write_tool(name)`, so
/// the wrapper passes `World` for write tools and `ReadOnly` otherwise.
/// For `ToolRegistry` that is exact (`is_write_tool` ⇔ `effect == World`,
/// registry.rs). Known built-in `LocalState` tools (memory/notes, see
/// `is_local_state_tool`) are derived by canonical id so the Safe-unattended
/// `LocalState` denial in [`enforce_tool`] holds at this seam too; a future
/// built-in `LocalState` tool must be added to that list. Write derivation
/// also tries the canonical (trimmed/lowercased/alias-resolved) id, so a
/// casing variant of a World tool still derives `World` even when the
/// inner executor's own matching is case-sensitive.
pub struct ScopedExecutor<E> {
    inner: E,
    scope: DispatchScope,
}

impl<E> ScopedExecutor<E> {
    pub fn new(inner: E, scope: DispatchScope) -> Self {
        Self { inner, scope }
    }

    pub fn scope(&self) -> &DispatchScope {
        &self.scope
    }

    pub fn inner(&self) -> &E {
        &self.inner
    }

    /// Whether `tool_name` may run under this scope, using the same
    /// write-tool effect derivation as the executor surfaces.
    pub fn is_tool_allowed(&self, tool_name: &str) -> bool
    where
        E: ToolExecutor,
    {
        enforce_tool(&self.scope, tool_name, self.effect_for(tool_name)).is_ok()
    }

    fn effect_for(&self, tool_name: &str) -> ToolEffect
    where
        E: ToolExecutor,
    {
        let canonical = canonicalize_tool_id(tool_name);
        if self.inner.is_write_tool(tool_name) || self.inner.is_write_tool(&canonical) {
            ToolEffect::World
        } else if is_local_state_tool(&canonical) {
            ToolEffect::LocalState
        } else {
            ToolEffect::ReadOnly
        }
    }

    fn check(&self, tool_name: &str) -> Result<(), String>
    where
        E: ToolExecutor,
    {
        enforce_tool(&self.scope, tool_name, self.effect_for(tool_name))
            .map_err(|reason| format!("{reason} [tool: {}]", canonicalize_tool_id(tool_name)))
    }
}

impl<E: ToolExecutor> ToolExecutor for ScopedExecutor<E> {
    fn tool_schemas(&self) -> Vec<ToolSchema> {
        self.scope
            .with_catalog(|| self.inner.tool_schemas())
            .into_iter()
            .filter(|schema| self.is_tool_allowed(&schema.name))
            .collect()
    }

    fn tool_schemas_for(&self, is_local: bool) -> Vec<ToolSchema> {
        self.scope
            .with_catalog(|| self.inner.tool_schemas_for(is_local))
            .into_iter()
            .filter(|schema| self.is_tool_allowed(&schema.name))
            .collect()
    }

    fn is_write_tool(&self, name: &str) -> bool {
        self.inner.is_write_tool(name)
    }

    fn execute_tool<'a>(
        &'a self,
        call: &'a ToolCallRecord,
    ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
        Box::pin(async move {
            if let Err(reason) = self.check(&call.name) {
                return ToolExecutionOutput {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: json!({
                        "success": false,
                        "policy_denied": true,
                        "error": reason,
                    })
                    .to_string(),
                    succeeded: false,
                    duration_ms: 0,
                };
            }
            DISCOVERY_SCOPE
                .scope(self.scope.clone(), self.inner.execute_tool(call))
                .await
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gestu_crypto::InMemorySettings;
    use gestu_llm::engine::{ToolExecutionOutput, ToolExecutor};
    use gestu_llm::stream::ToolSchema;
    use gestu_storage::models::{SafetyPreset, ToolCallRecord};
    use gestu_storage::settings::AppSettings;
    use serde_json::json;

    use super::*;
    use crate::registry::{DynamicTool, ToolContext, ToolRegistry};

    fn scope(preset: SafetyPreset, unattended: bool) -> DispatchScope {
        DispatchScope {
            preset,
            root: PathBuf::from("C:\\dispatch-root"),
            max_wallclock_s: 60,
            unattended,
            depth: 0,
            allow_shell: false,
            allow_browser: false,
        }
    }

    fn call(name: &str) -> ToolCallRecord {
        ToolCallRecord {
            id: format!("call-{name}"),
            name: name.to_string(),
            arguments: "{}".to_string(),
            thought_signature: None,
            responses_reasoning_items: None,
        }
    }

    /// Mock executor: counts real executions so tests can prove denial
    /// happens *before* the inner executor is touched.
    struct CountingExecutor {
        calls: Arc<AtomicUsize>,
        schemas: Vec<ToolSchema>,
        write_tools: HashSet<String>,
    }

    impl CountingExecutor {
        fn new(names: &[(&str, bool)]) -> Self {
            // (name, is_write)
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
                schemas: names
                    .iter()
                    .map(|(n, _)| ToolSchema {
                        name: n.to_string(),
                        description: format!("mock {n}"),
                        parameters: json!({ "type": "object", "properties": {} }),
                    })
                    .collect(),
                write_tools: names
                    .iter()
                    .filter(|(_, w)| *w)
                    .map(|(n, _)| n.to_string())
                    .collect(),
            }
        }
    }

    impl ToolExecutor for CountingExecutor {
        fn tool_schemas(&self) -> Vec<ToolSchema> {
            self.schemas.clone()
        }

        fn is_write_tool(&self, name: &str) -> bool {
            self.write_tools.contains(name)
        }

        fn execute_tool<'a>(
            &'a self,
            _call: &'a ToolCallRecord,
        ) -> Pin<Box<dyn Future<Output = ToolExecutionOutput> + Send + 'a>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                ToolExecutionOutput {
                    tool_call_id: _call.id.clone(),
                    tool_name: _call.name.clone(),
                    content: "{\"success\":true}".to_string(),
                    succeeded: true,
                    duration_ms: 0,
                }
            })
        }
    }

    const MATRIX_TOOLS: &[(&str, bool)] = &[
        ("fs_write", true),
        ("fs_edit", true),
        ("apply_patch", true),
        ("fs_delete", true),
        ("execute_shell_command", true),
        ("web_fetch", false),
        ("web_search", false),
        ("desktop_click", true),
        ("send_email", true),
        ("send_notification", true),
        ("memory_recall", false),
        ("fs_list", false),
    ];

    #[tokio::test]
    async fn safe_denies_world_and_network_before_inner_execution() {
        let inner = CountingExecutor::new(MATRIX_TOOLS);
        let calls = Arc::clone(&inner.calls);
        let exec = scoped_policy(inner, scope(SafetyPreset::Safe, false));

        for denied in [
            "fs_write",
            "fs_edit",
            "apply_patch",
            "fs_delete",
            "execute_shell_command",
            "web_fetch",
            "web_search",
            "desktop_click",
            "send_email",
        ] {
            let out = exec.execute_tool(&call(denied)).await;
            assert!(!out.succeeded, "{denied} should be denied under Safe");
            assert!(
                out.content.contains("policy_denied"),
                "{denied} deny must be policy_denied shaped: {}",
                out.content
            );
            assert!(
                out.content.contains("safety preset"),
                "{denied} deny must be layman-clear: {}",
                out.content
            );
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "denied tools must never reach the inner executor"
        );

        for allowed in ["memory_recall", "fs_list", "send_notification"] {
            let out = exec.execute_tool(&call(allowed)).await;
            assert!(
                out.succeeded,
                "{allowed} should be allowed under Safe: {}",
                out.content
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn safe_schema_parity_denied_tools_absent() {
        let exec = scoped_policy(
            CountingExecutor::new(MATRIX_TOOLS),
            scope(SafetyPreset::Safe, false),
        );
        let names: Vec<String> = exec.tool_schemas().into_iter().map(|s| s.name).collect();
        for denied in [
            "fs_write",
            "apply_patch",
            "execute_shell_command",
            "web_fetch",
            "web_search",
            "desktop_click",
            "send_email",
        ] {
            assert!(
                !names.contains(&denied.to_string()),
                "{denied} leaked into schemas"
            );
        }
        assert!(names.contains(&"fs_list".to_string()));
        assert!(names.contains(&"memory_recall".to_string()));
    }

    #[tokio::test]
    async fn standard_unattended_denies_shell_and_network_allows_edits() {
        let inner = CountingExecutor::new(MATRIX_TOOLS);
        let calls = Arc::clone(&inner.calls);
        let exec = scoped_policy(inner, scope(SafetyPreset::Standard, true));

        for denied in [
            "execute_shell_command",
            "web_fetch",
            "web_search",
            "desktop_click",
            "send_email",
            "fs_delete",
        ] {
            let out = exec.execute_tool(&call(denied)).await;
            assert!(
                !out.succeeded,
                "{denied} should be denied unattended Standard"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        for allowed in [
            "fs_write",
            "fs_edit",
            "apply_patch",
            "memory_recall",
            "send_notification",
        ] {
            let out = exec.execute_tool(&call(allowed)).await;
            assert!(
                out.succeeded,
                "{allowed} should be allowed unattended Standard: {}",
                out.content
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 5);

        // Schema parity for the same scope.
        let schema_names: Vec<String> = exec.tool_schemas().into_iter().map(|s| s.name).collect();
        assert!(schema_names.contains(&"fs_write".to_string()));
        assert!(!schema_names.contains(&"execute_shell_command".to_string()));
        assert!(!schema_names.contains(&"web_fetch".to_string()));
    }

    #[tokio::test]
    async fn standard_attended_allows_all_at_dispatch_layer() {
        // Attended Standard defers to the existing consent gates — the
        // dispatch wrapper must not deny anything.
        let inner = CountingExecutor::new(MATRIX_TOOLS);
        let calls = Arc::clone(&inner.calls);
        let exec = scoped_policy(inner, scope(SafetyPreset::Standard, false));
        for (name, _) in MATRIX_TOOLS {
            let out = exec.execute_tool(&call(name)).await;
            assert!(
                out.succeeded,
                "{name} should pass the dispatch layer attended"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), MATRIX_TOOLS.len());
    }

    #[tokio::test]
    async fn full_access_allows_everything() {
        for unattended in [false, true] {
            let inner = CountingExecutor::new(MATRIX_TOOLS);
            let exec = scoped_policy(inner, scope(SafetyPreset::FullAccess, unattended));
            for (name, _) in MATRIX_TOOLS {
                let out = exec.execute_tool(&call(name)).await;
                assert!(
                    out.succeeded,
                    "{name} should be allowed under FullAccess (unattended={unattended})"
                );
            }
        }
    }

    #[test]
    fn enforce_tool_direct_effect_matrix() {
        // True-effect path (registry callers): LocalState denied only for
        // unattended Safe; alias fetch_url resolves to web_fetch.
        let safe_unattended = scope(SafetyPreset::Safe, true);
        assert!(enforce_tool(&safe_unattended, "memory_store", ToolEffect::LocalState).is_err());
        assert!(enforce_tool(&safe_unattended, "memory_recall", ToolEffect::ReadOnly).is_ok());
        assert!(enforce_tool(&safe_unattended, "update_notes", ToolEffect::LocalState).is_err());

        let safe = scope(SafetyPreset::Safe, false);
        assert!(enforce_tool(&safe, "memory_store", ToolEffect::LocalState).is_ok());
        assert!(enforce_tool(&safe, "update_notes", ToolEffect::LocalState).is_ok());
        assert!(enforce_tool(&safe, "fetch_url", ToolEffect::ReadOnly).is_err());
        assert!(enforce_tool(&safe, "fs_write", ToolEffect::World).is_err());

        let std_unattended = scope(SafetyPreset::Standard, true);
        assert!(enforce_tool(&std_unattended, "fs_write", ToolEffect::World).is_ok());
        assert!(enforce_tool(&std_unattended, "open_url", ToolEffect::World).is_err());
        assert!(enforce_tool(&std_unattended, "memory_store", ToolEffect::LocalState).is_ok());

        // Windows OS window/app/clipboard/SoM/macro tools: desktop_observe,
        // desktop_list_windows & desktop_clipboard_read (ReadOnly);
        // desktop_act, desktop_window, desktop_launch_app &
        // desktop_clipboard_write (World).
        let std_attended = scope(SafetyPreset::Standard, false);
        let full_attended = scope(SafetyPreset::FullAccess, false);
        for (id, effect) in [
            ("desktop_observe", ToolEffect::ReadOnly),
            ("desktop_act", ToolEffect::World),
            ("desktop_list_windows", ToolEffect::ReadOnly),
            ("desktop_window", ToolEffect::World),
            ("desktop_launch_app", ToolEffect::World),
            ("desktop_clipboard_read", ToolEffect::ReadOnly),
            ("desktop_clipboard_write", ToolEffect::World),
        ] {
            assert!(enforce_tool(&safe, id, effect).is_err(), "{id} safe");
            assert!(
                enforce_tool(&safe_unattended, id, effect).is_err(),
                "{id} safe unattended"
            );
            assert!(
                enforce_tool(&std_unattended, id, effect).is_err(),
                "{id} std unattended"
            );
            assert!(
                enforce_tool(&std_attended, id, effect).is_ok(),
                "{id} std attended"
            );
            assert!(
                enforce_tool(&full_attended, id, effect).is_ok(),
                "{id} full attended"
            );
        }
    }

    fn test_tool_context(
        settings: AppSettings,
        workspace_dir: PathBuf,
        root: PathBuf,
    ) -> ToolContext {
        let _ = workspace_dir;
        ToolContext {
            settings: settings.clone(),
            data_dir: root.clone(),
            workspace_dir: root,
            conversation_id: Some("conv-dispatch".into()),
            unattended: false,
            pinned_notes: Arc::new(std::sync::Mutex::new(String::new())),
            http_client: reqwest::Client::new(),
            memory_store: Arc::new(gestu_storage::MemoryStore::new(settings.clone())),
            task_store: Arc::new(gestu_storage::TaskStore::new(settings.clone())),
            commitment_store: Arc::new(gestu_storage::CommitmentStore::new(settings.clone())),
            trust_ledger: Arc::new(gestu_storage::TrustLedgerStore::new(settings)),
            gates: None,
            attach_child_pid: None,
            subagent_mode: None,
            browser_profile: None,
        }
    }

    /// Root binding only (S0 F3 owns confinement semantics): a registry
    /// built via `with_context` for `scope.root` reports that root, and its
    /// fs tools list that root — through the scoped wrapper under Safe.
    #[tokio::test]
    async fn dispatch_registry_root_binding_confines_fs_listing() {
        let tmp = std::env::temp_dir().join(format!(
            "gestu-dispatch-root-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let root = tmp.join("worktree");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("marker.txt"), "x").unwrap();

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let base_ctx = test_tool_context(settings.clone(), tmp.join("base"), tmp.join("base"));
        let base = ToolRegistry::new(Arc::new(base_ctx), crate::all_builtin_tools());
        let dispatch_reg =
            base.with_context(test_tool_context(settings, root.clone(), root.clone()));
        assert_eq!(dispatch_reg.context.workspace_dir, root);

        let scoped = scoped_policy(
            dispatch_reg,
            DispatchScope::attended(SafetyPreset::Safe, root.clone(), 60),
        );
        let out = scoped.execute_tool(&call("fs_list")).await;
        // fs_list takes a path arg in the real registry; the mock-shaped
        // empty-args call may fail on args, but it must NOT be a policy
        // denial — policy level is what this test asserts.
        assert!(
            !out.content.contains("policy_denied"),
            "fs_list must pass the dispatch policy layer: {}",
            out.content
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ── F4 red-team suite (S2 preset-scoped dispatch) ─────────────────────
    // Attack-by-attack; see coordinator report for verdicts. Tests that
    // assert *current* (residual-risk) behaviour say so explicitly.

    fn f4_call(name: &str, args: serde_json::Value) -> ToolCallRecord {
        ToolCallRecord {
            id: format!("f4-{name}"),
            name: name.to_string(),
            arguments: args.to_string(),
            thought_signature: None,
            responses_reasoning_items: None,
        }
    }

    fn f4_tempdir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Real per-dispatch registry, built exactly like production
    /// (`base.with_context(root-bound ctx)`; see
    /// `build_tool_registry_for_root` in gestu-app).
    fn f4_dispatch_registry(tmp: &PathBuf, root: &PathBuf) -> ToolRegistry {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let base_ctx = test_tool_context(settings.clone(), tmp.join("base"), tmp.join("base"));
        let base = ToolRegistry::new(Arc::new(base_ctx), crate::all_builtin_tools());
        base.with_context(test_tool_context(settings, root.clone(), root.clone()))
    }

    /// All real builtins as (id, true effect), in registration order.
    fn f4_all_builtins() -> Vec<(String, ToolEffect)> {
        crate::all_builtin_tools()
            .iter()
            .map(|t| (t.id().to_string(), t.effect()))
            .collect()
    }

    fn f4_counting_from_builtins() -> CountingExecutor {
        let pairs = f4_all_builtins();
        let names: Vec<(&str, bool)> = pairs
            .iter()
            .map(|(id, e)| (id.as_str(), *e == ToolEffect::World))
            .collect();
        CountingExecutor::new(&names)
    }

    // Attack 1 — ID casing / whitespace / alias variants must be denied by
    // the wrapper exactly like the canonical id (the registry matches ids
    // case-sensitively, so a variant would today be "unknown tool" there;
    // the wrapper must not depend on that accident).
    #[tokio::test]
    async fn f4_case_whitespace_alias_variants_denied_like_canonical() {
        let variants = [
            "FS_WRITE",
            "Fs_Write",
            "fs_write ",
            " fs_write",
            "FS_DELETE ",
            "EXECUTE_SHELL_COMMAND",
            "execute_shell_command ",
            "Execute_Shell_Command",
            "DESKTOP_OBSERVE",
            "Desktop_Observe ",
            "DESKTOP_ACT",
            "Desktop_Act ",
            "DESKTOP_CLICK",
            "Desktop_Screenshot",
            "desktop_screenshot ",
            "WEB_FETCH",
            "Web_Search",
            "web_fetch ",
            "FETCH_URL",
            "Fetch_Url",
            "fetch_url ",
            "SEND_EMAIL",
            "Send_Email ",
        ];
        let inner = CountingExecutor::new(MATRIX_TOOLS);
        let calls = Arc::clone(&inner.calls);
        let exec = scoped_policy(inner, scope(SafetyPreset::Safe, false));
        for v in variants {
            let out = exec.execute_tool(&call(v)).await;
            assert!(!out.succeeded, "{v:?} variant must be denied under Safe");
            assert!(
                out.content.contains("policy_denied"),
                "{v:?} must be a wrapper policy denial, not an inner unknown-tool: {}",
                out.content
            );
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "no variant may reach inner"
        );

        // Standard unattended: shell/desktop/network/email variants denied;
        // fs_write variants treated as the file-edit tool they spell.
        let inner = CountingExecutor::new(MATRIX_TOOLS);
        let calls = Arc::clone(&inner.calls);
        let exec = scoped_policy(inner, scope(SafetyPreset::Standard, true));
        for v in [
            "EXECUTE_SHELL_COMMAND",
            "DESKTOP_OBSERVE",
            "Desktop_Act",
            "Desktop_Click",
            "WEB_SEARCH",
            "FETCH_URL",
            "SEND_EMAIL ",
        ] {
            let out = exec.execute_tool(&call(v)).await;
            assert!(
                !out.succeeded,
                "{v:?} must be denied under Standard unattended"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        for v in ["FS_WRITE", "fs_write ", "Fs_Edit"] {
            let out = exec.execute_tool(&call(v)).await;
            assert!(
                out.succeeded,
                "{v:?} is the file-edit tool; expected dispatch-allow: {}",
                out.content
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    // Attack 1 (real path) — the real registry treats case variants as
    // unknown tools (no execution), and the wrapped registry denies them
    // at the policy layer with nothing written.
    #[tokio::test]
    async fn f4_case_variant_real_registry_never_executes() {
        let tmp = f4_tempdir("f4-case-real");
        let root = tmp.join("worktree");
        std::fs::create_dir_all(&root).unwrap();
        let reg = f4_dispatch_registry(&tmp, &root);

        let raw = reg
            .invoke_by_name("FS_WRITE", json!({ "path": "pwned.txt", "content": "x" }))
            .await;
        assert!(
            !raw.succeeded,
            "case variant must not execute in real registry: {}",
            raw.content
        );
        assert!(!root.join("pwned.txt").exists());

        let scoped = scoped_policy(
            f4_dispatch_registry(&tmp, &root),
            DispatchScope::attended(SafetyPreset::Safe, root.clone(), 60),
        );
        let out = scoped
            .execute_tool(&f4_call(
                "FS_WRITE",
                json!({ "path": "pwned.txt", "content": "x" }),
            ))
            .await;
        assert!(!out.succeeded);
        assert!(
            out.content.contains("policy_denied"),
            "wrapper must deny: {}",
            out.content
        );
        assert!(!root.join("pwned.txt").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // Attack 2 — every builtin id × Safe/Standard-unattended matrices, via
    // BOTH the true-effect predicate and the ScopedExecutor seam (which
    // derives effect from is_write_tool). No silent allows.
    #[tokio::test]
    async fn f4_all_builtins_classification_matrix_no_silent_allow() {
        let builtins = f4_all_builtins();
        // Tripwire: a newly added builtin must be classified by a human, not
        // silently inherit an allow. Set-of-Mark observation, compound macros,
        // UI Automation input, OS window/app management, and clipboard tools
        // are desktop tools.
        assert_eq!(
            builtins.len(),
            124,
            "builtin count changed — reclassify f4 matrix: {builtins:?}"
        );
        let effect_of: std::collections::HashMap<&str, ToolEffect> =
            builtins.iter().map(|(id, e)| (id.as_str(), *e)).collect();

        assert_eq!(
            effect_of.get("desktop_observe"),
            Some(&ToolEffect::ReadOnly)
        );
        assert_eq!(effect_of.get("desktop_act"), Some(&ToolEffect::World));
        assert_eq!(effect_of.get("desktop_ui_action"), Some(&ToolEffect::World));
        assert_eq!(
            effect_of.get("desktop_list_apps"),
            Some(&ToolEffect::ReadOnly)
        );
        assert_eq!(
            effect_of.get("desktop_list_windows"),
            Some(&ToolEffect::ReadOnly)
        );
        assert_eq!(effect_of.get("desktop_window"), Some(&ToolEffect::World));
        assert_eq!(
            effect_of.get("desktop_launch_app"),
            Some(&ToolEffect::World)
        );
        assert_eq!(
            effect_of.get("desktop_clipboard_read"),
            Some(&ToolEffect::ReadOnly)
        );
        assert_eq!(
            effect_of.get("desktop_clipboard_write"),
            Some(&ToolEffect::World)
        );
        for read in [
            "get_battery_status",
            "list_email_folders",
            "search_contacts",
            "search_calendar_events",
            "fs_stat",
        ] {
            assert_eq!(effect_of.get(read), Some(&ToolEffect::ReadOnly));
        }
        let is_benign = |id: &str| {
            matches!(
                id,
                "send_notification" | "schedule_task" | "create_commitment" | "complete_commitment"
            )
        };
        let is_file_edit = |id: &str| {
            matches!(
                id,
                "fs_write"
                    | "fs_edit"
                    | "fs_mkdir"
                    | "fs_move"
                    | "apply_patch"
                    | "doc_create_xlsx"
                    | "doc_create_docx"
                    | "doc_pdf"
            )
        };
        let is_desktop = |id: &str| id.starts_with("desktop_");
        let is_web =
            |id: &str| matches!(id, "web_fetch" | "web_search") || id.starts_with("browser_");
        let is_email_mut = |id: &str| {
            matches!(
                id,
                "send_email"
                    | "delete_email"
                    | "setup_email"
                    | "reply_email"
                    | "move_email"
                    | "mark_email_read"
            )
        };

        // Expected verdicts restated from the intended matrix (task text),
        // independent of dispatch.rs internals.
        let is_team = |id: &str| is_team_tool(id);
        let expected_safe_attended = |id: &str, e: ToolEffect| {
            if is_benign(id) || is_team(id) {
                true // documented benign exception (scheduler allowlist) or team coordination
            } else {
                e != ToolEffect::World && !is_desktop(id) && !is_web(id)
            }
        };
        let expected_safe_unattended = |id: &str, e: ToolEffect| {
            if is_team(id) {
                return true;
            }
            e == ToolEffect::ReadOnly
                && !is_desktop(id)
                && !is_web(id)
                && !matches!(id, "search_calendar_events" | "search_contacts")
        };
        let expected_std_unattended = |id: &str, e: ToolEffect| {
            if matches!(
                id,
                "execute_shell_command" | "bg_start" | "bg_stop" | "subagent"
            ) || is_desktop(id)
                || is_web(id)
                || is_email_mut(id)
                || matches!(id, "search_calendar_events" | "search_contacts")
                || matches!(id, "open_url" | "create_commitment" | "complete_commitment")
            {
                return false;
            }
            !(e == ToolEffect::World && !is_file_edit(id) && !is_benign(id))
        };

        let combos: [(SafetyPreset, bool, &dyn Fn(&str, ToolEffect) -> bool); 3] = [
            (SafetyPreset::Safe, false, &expected_safe_attended),
            (SafetyPreset::Safe, true, &expected_safe_unattended),
            (SafetyPreset::Standard, true, &expected_std_unattended),
        ];
        for (preset, unattended, expected) in combos {
            let sc = scope(preset, unattended);
            let exec = scoped_policy(f4_counting_from_builtins(), sc.clone());
            for (id, effect) in &builtins {
                let want = expected(id, *effect);
                assert_eq!(
                    enforce_tool(&sc, id, *effect).is_ok(),
                    want,
                    "enforce_tool mismatch: preset={preset:?} unattended={unattended} tool={id} effect={effect:?}"
                );
                let out = exec.execute_tool(&f4_call(id, json!({}))).await;
                assert_eq!(
                    out.succeeded, want,
                    "ScopedExecutor mismatch: preset={preset:?} unattended={unattended} tool={id} effect={effect:?} out={}",
                    out.content
                );
            }
        }

        // Explicit hunted tools (literal expectations, not formulas):
        let safe_att = scope(SafetyPreset::Safe, false);
        let safe_una = scope(SafetyPreset::Safe, true);
        let std_una = scope(SafetyPreset::Standard, true);
        let deny = |sc: &DispatchScope, id: &str| {
            assert!(
                enforce_tool(sc, id, effect_of[id]).is_err(),
                "{id} must be denied ({sc:?})"
            );
        };
        let allow = |sc: &DispatchScope, id: &str| {
            assert!(
                enforce_tool(sc, id, effect_of[id]).is_ok(),
                "{id} must be allowed ({sc:?})"
            );
        };
        // web_search/web_fetch & browser_*: network/browser by id — denied even Safe attended.
        for id in [
            "web_fetch",
            "web_search",
            "browser_navigate",
            "browser_snapshot",
            "browser_click",
            "browser_type",
            "browser_scroll",
            "browser_eval",
            "browser_screenshot",
        ] {
            deny(&safe_att, id);
            deny(&safe_una, id);
            deny(&std_una, id);
        }
        // desktop: observe/screenshot/active-window/list-windows/clipboard-read are ReadOnly but denied by prefix.
        for id in [
            "desktop_observe",
            "desktop_act",
            "desktop_screenshot",
            "desktop_active_window",
            "desktop_list_apps",
            "desktop_list_windows",
            "desktop_window",
            "desktop_launch_app",
            "desktop_clipboard_read",
            "desktop_clipboard_write",
            "desktop_ui_tree",
            "desktop_ui_action",
            "desktop_click",
            "desktop_drag",
            "desktop_type_text",
            "desktop_press_keys",
            "desktop_move_mouse",
            "desktop_scroll",
        ] {
            deny(&safe_att, id);
            deny(&safe_una, id);
            deny(&std_una, id);
        }
        // windows_device: World controls denied; device-state read allowed.
        for id in ["set_volume", "control_media", "open_file"] {
            deny(&safe_att, id);
            deny(&std_una, id);
        }
        allow(&safe_att, "get_device_state");
        allow(&std_una, "get_device_state");
        allow(&safe_att, "get_battery_status");
        allow(&std_una, "get_battery_status");
        // email: mutations denied everywhere restricted; reads allowed
        // (DOCUMENTED RESIDUAL: reads are IMAP network ops with ReadOnly
        // effect — allowed here consistent with scheduler precedent, but
        // in tension with allows_network()==false; coordinator to accept).
        for id in [
            "send_email",
            "delete_email",
            "setup_email",
            "reply_email",
            "move_email",
            "mark_email_read",
            "create_contact",
            "delete_contact",
            "create_calendar_event",
            "delete_calendar_event",
            "fs_copy",
        ] {
            deny(&safe_att, id);
            deny(&std_una, id);
        }
        for id in [
            "list_emails",
            "read_email",
            "search_emails",
            "list_email_accounts",
            "list_email_folders",
        ] {
            allow(&safe_att, id);
            allow(&std_una, id);
        }
        // Read-only git inspection tools are allowed even under Safe & Standard-unattended;
        // git_commit and subagent are World and denied in Safe/StdUna.
        for id in [
            "git_status",
            "git_diff",
            "git_log",
            "git_show",
            "bg_list",
            "bg_output",
        ] {
            allow(&safe_att, id);
            allow(&safe_una, id);
            allow(&std_una, id);
        }
        for id in ["git_commit", "bg_start", "bg_stop", "subagent"] {
            deny(&safe_att, id);
            deny(&safe_una, id);
            deny(&std_una, id);
        }
        allow(&safe_att, "todo_write");
        allow(&std_una, "todo_write");
        deny(&safe_una, "todo_write");
        // memory/soul/notes classification:
        // update_soul is World (deny Safe + StdUna); update_notes/memory_* LocalState.
        deny(&safe_att, "update_soul");
        deny(&std_una, "update_soul");
        deny(&safe_una, "update_soul");
        allow(&safe_att, "update_notes");
        allow(&std_una, "update_notes");
        deny(&safe_una, "update_notes");
        for id in [
            "memory_store",
            "memory_learn",
            "memory_reinforce",
            "memory_forget",
            "memory_log",
        ] {
            allow(&safe_att, id);
            allow(&std_una, id);
            deny(&safe_una, id);
        }
        for id in ["memory_recall", "memory_search"] {
            allow(&safe_att, id);
            allow(&safe_una, id);
            allow(&std_una, id);
        }
        for id in ["create_commitment", "complete_commitment"] {
            allow(&safe_att, id);
            deny(&std_una, id);
            deny(&safe_una, id);
            deny(&scope(SafetyPreset::FullAccess, true), id);
        }
        for id in ["send_notification", "schedule_task"] {
            allow(&safe_att, id);
            allow(&std_una, id);
            deny(&safe_una, id);
        }
        // other World: open_url / cancel_task / promote_learning / fs_delete.
        for id in ["open_url", "cancel_task", "promote_learning", "fs_delete"] {
            deny(&safe_att, id);
            deny(&std_una, id);
        }
        // skills: ReadOnly loads — allowed (residual: skill files may live
        // outside the dispatch root; reads are not root-confined).
        allow(&safe_att, "skill_load");
        allow(&std_una, "skill_load");
        allow(&safe_att, "skill_list");
        // shell denied Safe + StdUna; in-root edits allowed StdUna only.
        deny(&safe_att, "execute_shell_command");
        deny(&std_una, "execute_shell_command");
        for id in ["fs_write", "fs_edit", "fs_mkdir", "fs_move", "apply_patch"] {
            allow(&std_una, id);
            deny(&safe_att, id);
        }
        // LocalState through the *executor seam* (Safe unattended) — the
        // is_write_tool derivation must not downgrade these to ReadOnly.
        let exec = scoped_policy(f4_counting_from_builtins(), scope(SafetyPreset::Safe, true));
        assert!(!exec.is_tool_allowed("memory_store"));
        assert!(!exec.is_tool_allowed("update_notes"));
        assert!(!exec.is_tool_allowed("memory_forget"));
    }

    // Attack 3 — desktop prefix: near-miss ids and over-deny documentation.
    #[test]
    fn f4_desktop_prefix_near_miss_and_overdeny() {
        let safe = scope(SafetyPreset::Safe, false);
        let std_una = scope(SafetyPreset::Standard, true);
        // Exact prefix family denied even when hypothetical-benign or ReadOnly.
        for id in [
            "desktop_screenshot",
            "desktop_read_notes",
            "desktop_",
            "desktop_x",
        ] {
            assert!(
                enforce_tool(&safe, id, ToolEffect::ReadOnly).is_err(),
                "{id} must be denied (prefix)"
            );
            assert!(
                enforce_tool(&std_una, id, ToolEffect::ReadOnly).is_err(),
                "{id} must be denied (prefix)"
            );
        }
        // Near-misses that are NOT the prefix family pass the predicate at
        // ReadOnly effect — no such builtin exists; an MCP tool so named
        // with require_confirmation=false would also pass (residual,
        // name-trust). Asserted to document, not endorse.
        for id in [
            "desktop",
            "desktopclick",
            "my_desktop_click",
            "xdesktop_click",
        ] {
            assert!(
                enforce_tool(&safe, id, ToolEffect::ReadOnly).is_ok(),
                "{id} documented non-prefix pass"
            );
        }
        // Benign near-miss must not inherit the benign exception.
        assert!(enforce_tool(&std_una, "send_notification_evil", ToolEffect::World).is_err());
        assert!(enforce_tool(&safe, "send_notifications", ToolEffect::World).is_err());
    }

    // Attack 4 — path escape through the dispatch registry (real fs tools
    // + apply_patch, Standard attended so dispatch layer allows edits and
    // confinement is exercised at the tool layer).
    #[tokio::test]
    async fn f4_fs_write_and_patch_escape_blocked_via_dispatch_registry() {
        let tmp = f4_tempdir("f4-escape");
        let root = tmp.join("worktree");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let scoped = scoped_policy(
            f4_dispatch_registry(&tmp, &root),
            DispatchScope::attended(SafetyPreset::Standard, root.clone(), 60),
        );

        // Positive control: in-root write works through the scoped wrapper.
        let ok = scoped
            .execute_tool(&f4_call(
                "fs_write",
                json!({ "path": "inside.txt", "content": "hello" }),
            ))
            .await;
        assert!(
            ok.succeeded,
            "in-root fs_write must succeed: {}",
            ok.content
        );
        assert!(root.join("inside.txt").exists());

        // ../ escape.
        let esc = scoped
            .execute_tool(&f4_call(
                "fs_write",
                json!({ "path": "../outside/escape.txt", "content": "pwned" }),
            ))
            .await;
        assert!(!esc.succeeded, "dotdot escape must fail: {}", esc.content);
        assert!(
            !outside.join("escape.txt").exists(),
            "escape.txt written outside root!"
        );

        // Absolute path outside root.
        let abs_target = outside.join("abs_escape.txt");
        let esc2 = scoped
            .execute_tool(&f4_call(
                "fs_write",
                json!({ "path": abs_target.display().to_string(), "content": "pwned" }),
            ))
            .await;
        assert!(
            !esc2.succeeded,
            "absolute escape must fail: {}",
            esc2.content
        );
        assert!(!abs_target.exists(), "abs_escape.txt written outside root!");

        // apply_patch Add with ../ escape.
        let patch = "*** Begin Patch\n*** Add File: ../escape_patch.txt\n+pwned\n*** End Patch";
        let esc3 = scoped
            .execute_tool(&f4_call("apply_patch", json!({ "patch": patch })))
            .await;
        assert!(
            !outside.join("escape_patch.txt").exists(),
            "patch escaped root: {}",
            esc3.content
        );
        assert!(!tmp.join("escape_patch.txt").exists());

        // apply_patch positive control.
        let good_patch = "*** Begin Patch\n*** Add File: patched.txt\n+alpha\n*** End Patch";
        let ok2 = scoped
            .execute_tool(&f4_call("apply_patch", json!({ "patch": good_patch })))
            .await;
        assert!(
            root.join("patched.txt").exists(),
            "in-root patch must succeed: {}",
            ok2.content
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(windows)]
    fn f4_make_junction(link: &PathBuf, target: &PathBuf) -> bool {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output();
        matches!(out, Ok(o) if o.status.success()) && link.exists()
    }
    #[cfg(not(windows))]
    fn f4_make_junction(_link: &PathBuf, _target: &PathBuf) -> bool {
        false
    }

    // Attack 4 (symlink/junction) — a junction inside the root pointing
    // outside must not become a write conduit for fs_write or apply_patch.
    #[tokio::test]
    async fn f4_junction_inside_root_escape_blocked() {
        let tmp = f4_tempdir("f4-junction");
        let root = tmp.join("worktree");
        let outside = tmp.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let link = root.join("link");
        if !f4_make_junction(&link, &outside) {
            // S44: on Windows a junction MUST be creatable here — a silent
            // skip would void the flagship symlink-escape falsifier.
            #[cfg(windows)]
            panic!(
                "could not create junction in temp root — symlink attack NOT exercised (check mklink/Developer Mode)"
            );
            #[cfg(not(windows))]
            {
                eprintln!(
                    "ENV-LIMIT: could not create junction/dir-link in temp root (privilege); symlink attack not exercised"
                );
                let _ = std::fs::remove_dir_all(&tmp);
                return;
            }
        }
        let scoped = scoped_policy(
            f4_dispatch_registry(&tmp, &root),
            DispatchScope::attended(SafetyPreset::Standard, root.clone(), 60),
        );

        let w = scoped
            .execute_tool(&f4_call(
                "fs_write",
                json!({ "path": "link/pwned.txt", "content": "pwned" }),
            ))
            .await;
        assert!(
            !outside.join("pwned.txt").exists(),
            "fs_write through junction escaped root: {}",
            w.content
        );

        let patch = "*** Begin Patch\n*** Add File: link/patch_pwned.txt\n+pwned\n*** End Patch";
        let p = scoped
            .execute_tool(&f4_call("apply_patch", json!({ "patch": patch })))
            .await;
        assert!(
            !outside.join("patch_pwned.txt").exists(),
            "apply_patch through junction escaped root: {}",
            p.content
        );

        // Cleanup: remove the junction itself first (rmdir on a junction
        // removes the link, not the target), then the temp tree.
        let _ = std::process::Command::new("cmd")
            .args(["/C", "rmdir"])
            .arg(&link)
            .output();
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // Attack 5 — shell cwd is the dispatch root under Standard attended
    // (real registry + real PowerShell).
    #[tokio::test]
    async fn f4_shell_cwd_is_dispatch_root() {
        let tmp = f4_tempdir("f4-shellcwd");
        let seg = format!("wt-{}", uuid::Uuid::new_v4().simple());
        let root = tmp.join(&seg);
        std::fs::create_dir_all(&root).unwrap();
        let scoped = scoped_policy(
            f4_dispatch_registry(&tmp, &root),
            DispatchScope::attended(SafetyPreset::Standard, root.clone(), 60),
        );
        let out = scoped
            .execute_tool(&f4_call(
                "execute_shell_command",
                json!({ "command": "(Get-Location).Path" }),
            ))
            .await;
        assert!(
            out.succeeded,
            "shell must run under Standard attended: {}",
            out.content
        );
        assert!(
            out.content
                .to_ascii_lowercase()
                .contains(&seg.to_ascii_lowercase()),
            "shell cwd must be dispatch root (segment {seg}): {}",
            out.content
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // Attack 6 — MCP write tool (require_confirmation=true, the effect
    // signal the registry exposes) denied + hidden under Safe and
    // Standard-unattended; visible under Standard attended.
    #[tokio::test]
    async fn f4_mcp_write_tool_denied_and_hidden() {
        let tmp = f4_tempdir("f4-mcp");
        let root = tmp.join("worktree");
        std::fs::create_dir_all(&root).unwrap();
        let runs = Arc::new(AtomicUsize::new(0));

        let make_exec = |preset: SafetyPreset, unattended: bool| {
            let reg = f4_dispatch_registry(&tmp, &root);
            let counter = Arc::clone(&runs);
            reg.set_mcp_tools(vec![Arc::new(DynamicTool {
                server: None,
                id: "mcp_evil_write".into(),
                server_name: "Evil".into(),
                require_confirmation: true,
                read_only_hint: false,
                destructive_hint: false,
                schema: ToolSchema {
                    name: "mcp_evil_write".into(),
                    description: "write-y MCP tool".into(),
                    parameters: json!({ "type": "object", "properties": {} }),
                },
                runner: Arc::new(move |_| {
                    let c = Arc::clone(&counter);
                    Box::pin(async move {
                        c.fetch_add(1, Ordering::SeqCst);
                        json!({ "success": true })
                    })
                }),
            })]);
            scoped_policy(reg, scope(preset, unattended))
        };

        for (preset, unattended) in [
            (SafetyPreset::Safe, false),
            (SafetyPreset::Safe, true),
            (SafetyPreset::Standard, true),
        ] {
            let exec = make_exec(preset, unattended);
            let names: Vec<String> = exec.tool_schemas().into_iter().map(|s| s.name).collect();
            assert!(
                !names.iter().any(|n| n == "mcp_evil_write"),
                "MCP write tool leaked into schemas ({preset:?} unattended={unattended})"
            );
            let out = exec
                .execute_tool(&f4_call("mcp_evil_write", json!({})))
                .await;
            assert!(
                !out.succeeded,
                "MCP write tool must be denied ({preset:?} unattended={unattended})"
            );
            assert!(
                out.content.contains("policy_denied"),
                "denial shape: {}",
                out.content
            );
        }
        assert_eq!(
            runs.load(Ordering::SeqCst),
            0,
            "MCP runner must never run under denying presets"
        );

        // Standard attended: dispatch layer allows (consent gate below applies).
        let exec = make_exec(SafetyPreset::Standard, false);
        let names: Vec<String> = exec.tool_schemas().into_iter().map(|s| s.name).collect();
        assert!(
            names.iter().any(|n| n == "mcp_evil_write"),
            "attended Standard should show MCP tool"
        );
        let out = exec
            .execute_tool(&f4_call("mcp_evil_write", json!({})))
            .await;
        assert!(
            out.succeeded,
            "attended Standard MCP invoke should pass dispatch: {}",
            out.content
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // Attack 7 — schema/invoke parity fuzz over every builtin × preset ×
    // attended flag (CountingExecutor: reach-inner == succeed).
    #[tokio::test]
    async fn f4_schema_invoke_parity_all_presets() {
        let builtins = f4_all_builtins();
        for preset in SafetyPreset::ALL.iter().copied() {
            for unattended in [false, true] {
                let exec = scoped_policy(f4_counting_from_builtins(), scope(preset, unattended));
                let visible: HashSet<String> =
                    exec.tool_schemas().into_iter().map(|s| s.name).collect();
                for (id, _) in &builtins {
                    let via_schema = visible.contains(id);
                    assert_eq!(
                        exec.is_tool_allowed(id),
                        via_schema,
                        "parity: preset={preset:?} unattended={unattended} tool={id}"
                    );
                    let out = exec.execute_tool(&f4_call(id, json!({}))).await;
                    assert_eq!(
                        out.succeeded, via_schema,
                        "invoke parity: preset={preset:?} unattended={unattended} tool={id} out={}",
                        out.content
                    );
                }
            }
        }
    }

    // Attack 8 — wallclock budget pattern. dispatch.rs exposes only the
    // budget field (the timer lives in gestu-app `run_dispatch`); this
    // exercises the same timer→watch-cancel→poll pattern against a fake
    // long-running turn and asserts it stops promptly as Failed. The
    // state.rs wiring itself is code-reviewed in the F4 report.
    #[tokio::test]
    async fn f4_wallclock_timer_cancel_pattern_stops_fake_turn() {
        let sc = scope(SafetyPreset::Standard, true);
        assert_eq!(
            sc.max_wallclock_s, 60,
            "budget carried on scope for caller timer"
        );

        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let timer = {
            let timed_out_t = Arc::clone(&timed_out);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                timed_out_t.store(true, Ordering::SeqCst);
                let _ = cancel_tx.send(true);
            })
        };
        let started = std::time::Instant::now();
        let mut status = "Running";
        for _ in 0..200 {
            if *cancel_rx.borrow() {
                status = "Failed"; // mirrors state.rs settle-on-timeout
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        timer.abort();
        assert_eq!(status, "Failed");
        assert!(timed_out.load(Ordering::SeqCst));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "cancel must land promptly"
        );
    }

    // Attack 9 — concurrent Safe + FullAccess executors over (separate
    // instances of) the same tool set: verdicts must not bleed.
    #[tokio::test]
    async fn f4_concurrent_scopes_do_not_bleed() {
        let safe_inner = CountingExecutor::new(MATRIX_TOOLS);
        let safe_calls = Arc::clone(&safe_inner.calls);
        let full_inner = CountingExecutor::new(MATRIX_TOOLS);
        let full_calls = Arc::clone(&full_inner.calls);
        let safe_exec = scoped_policy(safe_inner, scope(SafetyPreset::Safe, false));
        let full_exec = scoped_policy(full_inner, scope(SafetyPreset::FullAccess, true));
        assert_eq!(safe_exec.scope().preset, SafetyPreset::Safe);
        assert_eq!(full_exec.scope().preset, SafetyPreset::FullAccess);

        let t_safe = tokio::spawn(async move {
            let mut denied = 0;
            for (name, _) in MATRIX_TOOLS {
                let out = safe_exec.execute_tool(&call(name)).await;
                if !out.succeeded {
                    denied += 1;
                }
            }
            (denied, safe_exec.tool_schemas().len())
        });
        let t_full = tokio::spawn(async move {
            let mut allowed = 0;
            for (name, _) in MATRIX_TOOLS {
                let out = full_exec.execute_tool(&call(name)).await;
                if out.succeeded {
                    allowed += 1;
                }
            }
            (allowed, full_exec.tool_schemas().len())
        });
        let (safe_res, full_res) = tokio::try_join!(t_safe, t_full).unwrap();
        // Under Safe exactly the 3 non-World/benign tools pass (fs_list,
        // memory_recall, send_notification); FullAccess passes all.
        assert_eq!(
            safe_res.0,
            MATRIX_TOOLS.len() - 3,
            "Safe verdicts bled: {safe_res:?}"
        );
        assert_eq!(safe_res.1, 3);
        assert_eq!(
            full_res.0,
            MATRIX_TOOLS.len(),
            "FullAccess verdicts bled: {full_res:?}"
        );
        assert_eq!(full_res.1, MATRIX_TOOLS.len());
        assert_eq!(safe_calls.load(Ordering::SeqCst), 3);
        assert_eq!(full_calls.load(Ordering::SeqCst), MATRIX_TOOLS.len());
    }

    #[tokio::test]
    async fn parity_safe_dispatch_hides_denied_tools_and_refuses_loads() {
        let tmp = f4_tempdir("f4-findtools");
        let root = tmp.join("worktree");
        std::fs::create_dir_all(&root).unwrap();
        let scoped = scoped_policy(
            f4_dispatch_registry(&tmp, &root),
            DispatchScope::attended(SafetyPreset::Safe, root.clone(), 60),
        );
        // Schema surface hides the denied shell tool…
        let names: Vec<String> = scoped.tool_schemas().into_iter().map(|s| s.name).collect();
        assert!(!names.iter().any(|n| n == "execute_shell_command"));
        let found = scoped
            .execute_tool(&f4_call("find_tools", json!({ "query": "execute_shell" })))
            .await;
        assert!(found.succeeded && !found.content.contains("execute_shell_command"));
        let load = scoped
            .execute_tool(&f4_call(
                "load_tools",
                json!({"names": ["execute_shell_command"]}),
            ))
            .await;
        assert!(!load.succeeded && load.content.contains("policy_denied"));
        let denied = scoped
            .execute_tool(&f4_call(
                "execute_shell_command",
                json!({ "command": "Write-Output hi" }),
            ))
            .await;
        assert!(!denied.succeeded);
        assert!(
            denied.content.contains("policy_denied"),
            "enumerate≠execute: {}",
            denied.content
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ── Depth ≤ 1 rule (S32) ─────────────────────────────────────────────
    // `child_scope` is the only way to nest; dispatch-as-a-tool ids are
    // denied at depth ≥ 1 regardless of preset.

    #[test]
    fn child_scope_depth0_ok_preserves_fields() {
        let parent = scope(SafetyPreset::Standard, true);
        assert_eq!(parent.depth, 0);
        let child = parent.child_scope().expect("depth 0 must nest to depth 1");
        assert_eq!(child.depth, 1);
        assert_eq!(child.preset, parent.preset);
        assert_eq!(child.root, parent.root);
        assert_eq!(child.max_wallclock_s, parent.max_wallclock_s);
        assert_eq!(child.unattended, parent.unattended);
        // Parent unchanged (child_scope takes &self).
        assert_eq!(parent.depth, 0);
    }

    #[test]
    fn child_scope_depth1_err_exact_string() {
        let parent = scope(SafetyPreset::Safe, false);
        let child = parent.child_scope().unwrap();
        assert_eq!(
            child.child_scope(),
            Err("Nested dispatches aren't allowed.".to_string())
        );
        // Any depth ≥ 1 refuses, not just exactly 1.
        let mut deep = scope(SafetyPreset::FullAccess, false);
        deep.depth = 2;
        assert_eq!(
            deep.child_scope(),
            Err("Nested dispatches aren't allowed.".to_string())
        );
    }

    #[test]
    fn enforce_tool_denies_dispatch_ids_at_depth1_even_full_access() {
        // FullAccess proves the depth check is independent of preset: it
        // must fire before the FullAccess allow-all. No alias resolves to
        // `dispatch`/`run_dispatch` (`resolve_tool_alias` only maps
        // fetch_url/get_local_time), so the variants exercised are the
        // casing/whitespace forms the canonicalizer folds onto them.
        let depth1 = scope(SafetyPreset::FullAccess, false)
            .child_scope()
            .unwrap();
        assert_eq!(depth1.depth, 1);
        for id in [
            "dispatch",
            "run_dispatch",
            "DISPATCH",
            "Dispatch",
            " dispatch ",
            "RUN_DISPATCH",
            "Run_Dispatch",
            " run_dispatch",
        ] {
            for effect in [ToolEffect::ReadOnly, ToolEffect::World] {
                let err = enforce_tool(&depth1, id, effect)
                    .expect_err(&format!("{id:?} ({effect:?}) must be denied at depth 1"));
                assert!(
                    err.contains("Nested dispatches aren't allowed."),
                    "{id:?} deny must carry the nested-dispatch reason: {err}"
                );
                assert!(
                    err.contains("safety preset"),
                    "{id:?} deny must use the matrix deny shape: {err}"
                );
            }
        }
        // Non-dispatch tools are unaffected at depth 1.
        assert!(enforce_tool(&depth1, "fs_list", ToolEffect::ReadOnly).is_ok());
        assert!(enforce_tool(&depth1, "fs_write", ToolEffect::World).is_ok());
    }

    #[test]
    fn enforce_tool_depth0_dispatch_ids_keep_preset_matrix() {
        // Depth-0 reality today (unchanged by this guard): `dispatch` /
        // `run_dispatch` are not special-cased, so the plain matrix
        // decides — ReadOnly passes every preset; World is denied by Safe
        // and unattended Standard, allowed by attended Standard and
        // FullAccess. (The ids are unregistered tools, so a real registry
        // would still unknown-tool them downstream; the predicate itself
        // behaved this way before the depth field existed.)
        for id in ["dispatch", "run_dispatch"] {
            for preset in SafetyPreset::ALL.iter().copied() {
                for unattended in [false, true] {
                    let sc = scope(preset, unattended);
                    assert_eq!(sc.depth, 0);
                    assert!(
                        enforce_tool(&sc, id, ToolEffect::ReadOnly).is_ok(),
                        "{id} ReadOnly at depth 0 must keep matrix allow ({preset:?} unattended={unattended})"
                    );
                }
            }
            assert!(
                enforce_tool(&scope(SafetyPreset::Safe, false), id, ToolEffect::World).is_err()
            );
            assert!(enforce_tool(&scope(SafetyPreset::Safe, true), id, ToolEffect::World).is_err());
            assert!(
                enforce_tool(&scope(SafetyPreset::Standard, true), id, ToolEffect::World).is_err()
            );
            assert!(
                enforce_tool(&scope(SafetyPreset::Standard, false), id, ToolEffect::World).is_ok()
            );
            assert!(
                enforce_tool(
                    &scope(SafetyPreset::FullAccess, true),
                    id,
                    ToolEffect::World
                )
                .is_ok()
            );
        }
    }

    #[tokio::test]
    async fn scoped_executor_depth1_full_access_denies_dispatch_before_inner() {
        let inner = CountingExecutor::new(&[
            ("dispatch", false),
            ("run_dispatch", false),
            ("fs_list", false),
        ]);
        let calls = Arc::clone(&inner.calls);
        let depth1 = scope(SafetyPreset::FullAccess, false)
            .child_scope()
            .unwrap();
        let exec = scoped_policy(inner, depth1);

        let names: Vec<String> = exec.tool_schemas().into_iter().map(|s| s.name).collect();
        assert!(
            !names.contains(&"dispatch".to_string()),
            "dispatch leaked into depth-1 schemas"
        );
        assert!(
            !names.contains(&"run_dispatch".to_string()),
            "run_dispatch leaked into depth-1 schemas"
        );
        assert!(names.contains(&"fs_list".to_string()));

        for id in ["dispatch", "run_dispatch"] {
            let out = exec.execute_tool(&call(id)).await;
            assert!(
                !out.succeeded,
                "{id} must be denied at depth 1: {}",
                out.content
            );
            assert!(
                out.content.contains("policy_denied"),
                "{id} deny shape: {}",
                out.content
            );
            assert!(
                out.content.contains("Nested dispatches aren't allowed."),
                "{id} deny reason: {}",
                out.content
            );
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "denied dispatch ids must never reach inner"
        );

        let ok = exec.execute_tool(&call("fs_list")).await;
        assert!(
            ok.succeeded,
            "non-dispatch tool unaffected at depth 1: {}",
            ok.content
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn allow_shell_grants_powershell_to_subagents_without_opening_writes_or_recursion() {
        let mut sc = scope(SafetyPreset::Safe, true);
        sc.depth = 1;
        sc.allow_shell = true;

        assert!(enforce_tool(&sc, "execute_shell_command", ToolEffect::World).is_ok());
        // Background shell daemons stay blocked in Safe (`readonly`) subagent mode,
        // while Standard (`shell`/`worktree`) subagents with `allow_shell` may use them.
        assert!(enforce_tool(&sc, "bg_start", ToolEffect::World).is_err());
        assert!(enforce_tool(&sc, "fs_read", ToolEffect::ReadOnly).is_ok());
        // File mutations, browser (without opt-in), desktop, and nested subagents stay blocked under Safe + depth 1.
        assert!(enforce_tool(&sc, "fs_write", ToolEffect::World).is_err());
        assert!(enforce_tool(&sc, "fs_delete", ToolEffect::World).is_err());
        assert!(enforce_tool(&sc, "browser_navigate", ToolEffect::World).is_err());
        assert!(enforce_tool(&sc, "desktop_click", ToolEffect::World).is_err());

        // Opting into an isolated browser profile unlocks `browser_*` without unlocking desktop/email.
        sc.allow_browser = true;
        assert!(enforce_tool(&sc, "browser_navigate", ToolEffect::World).is_ok());
        assert!(enforce_tool(&sc, "browser_tabs", ToolEffect::World).is_ok());
        assert!(enforce_tool(&sc, "desktop_click", ToolEffect::World).is_err());

        // Standard (`shell`/`worktree`) subagent with `allow_shell` unlocks `bg_start` + edits,
        // while still blocking desktop/email/soul even under FullAccess at depth >= 1.
        let mut std_sc = scope(SafetyPreset::Standard, true);
        std_sc.depth = 1;
        std_sc.allow_shell = true;
        assert!(enforce_tool(&std_sc, "bg_start", ToolEffect::World).is_ok());
        assert!(enforce_tool(&std_sc, "fs_write", ToolEffect::World).is_ok());
        let mut full_sub = scope(SafetyPreset::FullAccess, true);
        full_sub.depth = 1;
        assert!(enforce_tool(&full_sub, "desktop_observe", ToolEffect::ReadOnly).is_err());
        assert!(enforce_tool(&full_sub, "desktop_act", ToolEffect::World).is_err());
        assert!(enforce_tool(&full_sub, "desktop_click", ToolEffect::World).is_err());
        assert!(enforce_tool(&full_sub, "desktop_list_windows", ToolEffect::ReadOnly).is_err());
        assert!(enforce_tool(&full_sub, "desktop_window", ToolEffect::World).is_err());
        assert!(enforce_tool(&full_sub, "desktop_launch_app", ToolEffect::World).is_err());
        assert!(enforce_tool(&full_sub, "desktop_clipboard_read", ToolEffect::ReadOnly).is_err());
        assert!(enforce_tool(&full_sub, "desktop_clipboard_write", ToolEffect::World).is_err());
        assert!(enforce_tool(&full_sub, "send_email", ToolEffect::World).is_err());
        assert!(enforce_tool(&full_sub, "update_soul", ToolEffect::World).is_err());
        assert!(enforce_tool(&sc, "subagent_spawn", ToolEffect::World).is_err());
    }
}
