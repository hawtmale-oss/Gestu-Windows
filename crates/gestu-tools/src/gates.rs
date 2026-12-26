use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use gestu_storage::settings::AppSettings;
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};

// A delayed phone reply must never target a counter restarted at one.
// Stay in the exact integer range of all clients, including JavaScript.
fn fresh_request_id() -> u64 {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Randomize the starting point once per process. Each subsequent
    // request keeps its FIFO ordering, with over 2^52 safe IDs to spare.
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    NEXT.get_or_init(|| {
        let (_, bits) = uuid::Uuid::new_v4().as_u64_pair();
        AtomicU64::new((bits & ((1_u64 << 52) - 1)) + 1)
    })
    .fetch_add(1, Ordering::Relaxed)
}

pub const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_secs(120);

/// Returns true only when Full-Access / Turbo mode is both turned on in settings AND permitted
/// by the user's current plan (`ProFeature::FullAccessMode` requires Gestu Pro).
pub fn is_effective_full_access(settings: &AppSettings) -> bool {
    settings.is_full_access_mode()
        && !gestu_llm::pro::is_feature_locked_now(
            gestu_llm::pro::ProFeature::FullAccessMode,
            settings,
        )
}

pub type ApprovalWakeupFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DestructiveActionType {
    TaskCancel,
    CommitmentChange,
    HostFileWrite,
    HostFileDelete,
    ShellCommand,
    DesktopControl,
    McpWrite,
    EmailSend,
    EmailDelete,
    EmailOrganize,
    PersonalDataChange,
    FileCopy,
    DeviceToggle,
    Other,
}

impl DestructiveActionType {
    /// Only offer session consent for actions that can actually remember it.
    pub fn allows_session_consent(self) -> bool {
        !matches!(
            self,
            Self::HostFileDelete
                | Self::EmailSend
                | Self::EmailDelete
                | Self::EmailOrganize
                | Self::PersonalDataChange
                | Self::FileCopy
                | Self::CommitmentChange
                | Self::TaskCancel
        )
    }

    pub fn is_mandatory(self) -> bool {
        !matches!(self, Self::DeviceToggle | Self::Other)
    }
}

#[derive(Debug, Clone)]
pub struct DestructiveActionRequest {
    pub id: u64,
    pub action_type: DestructiveActionType,
    pub title: String,
    pub target_name: String,
    pub details: Vec<(String, String)>,
    pub destination: String,
    pub conversation_id: Option<String>,
    /// Whether this specific prompt supports "Allow for session" (always `false` for
    /// `confirm_action_mandatory` and one-shot action types like `HostFileDelete`).
    pub allows_session_consent: bool,
}

impl DestructiveActionRequest {
    /// Both approval surfaces must show the same recipients, thread and draft.
    pub fn review_text(&self) -> String {
        let mut text = self.target_name.clone();
        if self.action_type == DestructiveActionType::EmailSend {
            for (key, value) in &self.details {
                if !value.is_empty() {
                    text.push_str(&format!("\n{key}: {value}"));
                }
            }
        }
        text
    }
}

/// One queued entry in the Approve Center. Returned oldest-first by
/// `pending_queue()` on every gate (and aggregated by `ConsentGates`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingQueueEntry {
    pub id: u64,
    pub kind: &'static str,
    pub summary: String,
}

struct PendingSlot<R, A> {
    request: R,
    tx: oneshot::Sender<A>,
}

/// Recover-on-poison lock (established idiom, cf. mcp/stdio.rs): a panicking
/// holder must not permanently wedge a consent gate — fail-closed behaviour
/// is preserved by the callers' timeout/drop paths, not by poisoning.
fn lock_queue<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Recover-on-poison `RwLock` read (mirror of `lock_queue` above; cf.
/// gestu-storage `read_recover`): a panicking holder must not permanently
/// wedge later readers.
pub(crate) fn read_recover<T>(lock: &std::sync::RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// Recover-on-poison `RwLock` write (mirror of `lock_queue` above; cf.
/// gestu-storage `write_recover`).
pub(crate) fn write_recover<T>(lock: &std::sync::RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn bump_notify(notify: &watch::Sender<u64>) {
    notify.send_modify(|v| *v = v.wrapping_add(1));
}

/// Queue helpers. Every gate keeps a FIFO `VecDeque` of pending slots;
/// callers wait on their own oneshot, so approval/denial/timeout resolves
/// exactly its own slot. `respond`/`resolve` may answer ANY queued id
/// (Approve Center), not just the head.
fn enqueue_pending<R, A>(
    queue: &std::sync::Mutex<VecDeque<PendingSlot<R, A>>>,
    slot: PendingSlot<R, A>,
) -> usize {
    let mut guard = lock_queue(queue);
    guard.push_back(slot);
    guard.len()
}

fn take_pending<R, A>(
    queue: &std::sync::Mutex<VecDeque<PendingSlot<R, A>>>,
    id: u64,
    id_of: fn(&R) -> u64,
) -> Option<PendingSlot<R, A>> {
    let mut guard = lock_queue(queue);
    let pos = guard.iter().position(|s| id_of(&s.request) == id)?;
    guard.remove(pos)
}

fn remove_pending<R, A>(
    queue: &std::sync::Mutex<VecDeque<PendingSlot<R, A>>>,
    id: u64,
    id_of: fn(&R) -> u64,
) -> bool {
    take_pending(queue, id, id_of).is_some()
}

/// RAII cleanup: dropping/cancelling/timing out a caller removes exactly its
/// own queued slot (fail-closed: that caller resolves as deny/dismiss/cancel
/// via its timeout path, never as an approval).
struct ClearOnDrop<R, A> {
    id: u64,
    pending: Arc<std::sync::Mutex<VecDeque<PendingSlot<R, A>>>>,
    notify: Arc<watch::Sender<u64>>,
    id_of: fn(&R) -> u64,
}

impl<R, A> Drop for ClearOnDrop<R, A> {
    fn drop(&mut self) {
        let removed = {
            let mut guard = lock_queue(&self.pending);
            match guard
                .iter()
                .position(|s| (self.id_of)(&s.request) == self.id)
            {
                Some(pos) => {
                    guard.remove(pos);
                    true
                }
                None => false,
            }
        };
        if removed {
            bump_notify(&self.notify);
        }
    }
}

/// Ordering guarantee (all five gates): requests are enqueued FIFO *before*
/// the caller waits, so concurrent callers queue instead of overwriting or
/// orphaning each other. `current_pending()` returns the oldest (head)
/// entry — back-compat for the legacy single-banner UI — while
/// `pending_queue()` / `pending_count()` expose the whole queue and
/// `respond`/`resolve(id, ..)` can answer any queued item.
///
/// Turn serialization: action/root/soul keep one turn in flight per gate —
/// a caller enqueues first (so it is visible and answerable), then waits
/// for `turn_lock` before awaiting its decision as the active turn. Only the
/// turn holder awaits as head; queued callers behind it are still safely
/// queued (memory/plan have no turn lock and await immediately). Answering
/// the head first preserves turn order; resolving a non-head entry buffers
/// its decision on its oneshot until its turn arrives.
pub struct ActionConfirmationGate {
    settings: AppSettings,
    turn_lock: AsyncMutex<()>,
    pending: Arc<std::sync::Mutex<VecDeque<PendingSlot<DestructiveActionRequest, bool>>>>,
    session_allowed_types: std::sync::Mutex<std::collections::HashSet<DestructiveActionType>>,
    session_allowed_shell_prefixes: std::sync::Mutex<std::collections::HashSet<String>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
    wakeup: Option<ApprovalWakeupFn>,
    on_permission_hook: std::sync::Mutex<Option<PermissionHookFn>>,
}

pub type PermissionHookFn = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// Extracts a safe command prefix (binary + optional subcommand, e.g. `"cargo test"`,
/// `"git status"`, `"pytest"`) for session-wide shell allowlisting. Delegates to the
/// fail-closed PowerShell AST analyzer so pipelines, redirections, subexpressions, backtick
/// escapes, or dangerous commands can never be session-cached.
pub fn safe_shell_session_prefix(command: &str) -> Option<String> {
    crate::ps_ast::safe_session_prefix(command)
}

impl ActionConfirmationGate {
    pub fn new(settings: AppSettings, wakeup: Option<ApprovalWakeupFn>) -> Self {
        let (tx, rx) = watch::channel(0u64);
        Self {
            settings,
            turn_lock: AsyncMutex::new(()),
            pending: Arc::new(std::sync::Mutex::new(VecDeque::new())),
            session_allowed_types: std::sync::Mutex::new(std::collections::HashSet::new()),
            session_allowed_shell_prefixes: std::sync::Mutex::new(std::collections::HashSet::new()),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
            wakeup,
            on_permission_hook: std::sync::Mutex::new(None),
        }
    }

    pub fn set_permission_hook(&self, hook: PermissionHookFn) {
        if let Ok(mut g) = self.on_permission_hook.lock() {
            *g = Some(hook);
        }
    }

    pub fn is_session_allowed(
        &self,
        action_type: DestructiveActionType,
        command_hint: Option<&str>,
    ) -> bool {
        if action_type == DestructiveActionType::ShellCommand {
            if let Some(cmd) = command_hint {
                let analysis = crate::ps_ast::analyze_powershell(cmd);
                if analysis.risk >= crate::ps_ast::PsRisk::Dangerous || analysis.is_file_deletion()
                {
                    return false;
                }
                if self
                    .session_allowed_types
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&DestructiveActionType::ShellCommand)
                {
                    return true;
                }
                if let Some(prefix) = safe_shell_session_prefix(cmd) {
                    return self
                        .session_allowed_shell_prefixes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(&prefix);
                }
                return false;
            }
            return self
                .session_allowed_types
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&DestructiveActionType::ShellCommand);
        }
        self.session_allowed_types
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&action_type)
    }

    pub fn clear_session_allowances(&self) {
        self.session_allowed_types
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.session_allowed_shell_prefixes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Approves `request_id` AND remembers the permission for the remainder of this session:
    /// - For shell commands, remembers `DestructiveActionType::ShellCommand` so subsequent
    ///   non-dangerous, non-deleting PowerShell commands (including pipelines/multiline scripts)
    ///   proceed without re-prompting, while dangerous/file-deleting commands still ask.
    /// - For file writes / browser actions / desktop control / MCP writes, remembers that
    ///   `DestructiveActionType`.
    /// - Destructive deletions and outbound emails stay per-call (approves this request only).
    pub fn respond_allow_session(&self, request_id: u64) -> bool {
        let Some(slot) = take_pending(&self.pending, request_id, |r| r.id) else {
            return false;
        };
        if slot.request.allows_session_consent {
            match slot.request.action_type {
                DestructiveActionType::ShellCommand => {
                    self.session_allowed_types
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(DestructiveActionType::ShellCommand);
                    let cmd = slot
                        .request
                        .details
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("command"))
                        .map(|(_, v)| v.as_str())
                        .unwrap_or(slot.request.target_name.as_str());
                    if let Some(prefix) = safe_shell_session_prefix(cmd) {
                        self.session_allowed_shell_prefixes
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(prefix);
                    }
                }
                kind if !kind.allows_session_consent() => {
                    // High-impact irreversible actions never auto-allow for the entire session.
                }
                other => {
                    self.session_allowed_types
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(other);
                }
            }
        }
        bump_notify(&self.notify_tx);
        let _ = slot.tx.send(true);
        true
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn is_confirmation_required(&self, action_type: DestructiveActionType) -> bool {
        // File deletion ALWAYS requires explicit confirmation, even in Full Access / Turbo mode.
        if action_type == DestructiveActionType::HostFileDelete {
            return true;
        }
        if is_effective_full_access(&self.settings) {
            return false;
        }
        action_type.is_mandatory() || self.settings.confirm_destructive_actions()
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    /// Oldest queued request (head). Back-compat for existing single-banner UI.
    pub fn current_pending(&self) -> Option<DestructiveActionRequest> {
        lock_queue(&self.pending).front().map(|s| s.request.clone())
    }

    pub fn pending_count(&self) -> usize {
        lock_queue(&self.pending).len()
    }

    /// Snapshots of every queued request, oldest-first.
    pub fn pending_queue(&self) -> Vec<PendingQueueEntry> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| PendingQueueEntry {
                id: s.request.id,
                kind: "action",
                summary: format!(
                    "Approval needed: {} — {}",
                    s.request.title,
                    s.request.review_text()
                ),
            })
            .collect()
    }

    /// Full clones of every queued request, oldest-first.
    pub fn pending_requests(&self) -> Vec<DestructiveActionRequest> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| s.request.clone())
            .collect()
    }

    pub fn respond(&self, request_id: u64, allow: bool) -> bool {
        match take_pending(&self.pending, request_id, |r| r.id) {
            Some(slot) => {
                bump_notify(&self.notify_tx);
                let _ = slot.tx.send(allow);
                true
            }
            None => false,
        }
    }

    /// Approve Center alias for `respond`: resolve any queued id.
    pub fn resolve(&self, request_id: u64, approved: bool) -> bool {
        self.respond(request_id, approved)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn confirm_action(
        &self,
        action_type: DestructiveActionType,
        title: impl Into<String>,
        target_name: impl Into<String>,
        details: Vec<(String, String)>,
        destination: impl Into<String>,
        conversation_id: Option<String>,
    ) -> bool {
        if !self.is_confirmation_required(action_type) {
            return true;
        }
        let target_str: String = target_name.into();
        let cmd_hint = details
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("command"))
            .map(|(_, v)| v.as_str())
            .or(Some(target_str.as_str()));
        if self.is_session_allowed(action_type, cmd_hint) {
            return true;
        }

        let id = fresh_request_id();
        let title_str: String = title.into();
        let req = DestructiveActionRequest {
            id,
            action_type,
            title: title_str.clone(),
            target_name: target_str.clone(),
            details,
            destination: destination.into(),
            conversation_id,
            allows_session_consent: action_type.allows_session_consent(),
        };
        let summary = format!("Approval needed: {} — {}", req.title, req.target_name);
        if let Ok(g) = self.on_permission_hook.lock()
            && let Some(hook) = g.as_ref()
        {
            hook("PermissionRequest", &title_str, &target_str);
        }
        let (tx, rx) = oneshot::channel();
        enqueue_pending(&self.pending, PendingSlot { request: req, tx });
        bump_notify(&self.notify_tx);

        if let Some(cb) = &self.wakeup {
            cb(&summary);
        }

        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &DestructiveActionRequest| r.id,
        };

        let _turn = self.turn_lock.lock().await;
        let cmd_hint_after = lock_queue(&self.pending)
            .iter()
            .find(|s| s.request.id == id)
            .and_then(|s| {
                s.request
                    .details
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("command"))
                    .map(|(_, v)| v.clone())
                    .or_else(|| Some(s.request.target_name.clone()))
            });
        if !self.is_confirmation_required(action_type)
            || self.is_session_allowed(action_type, cmd_hint_after.as_deref())
        {
            remove_pending(&self.pending, id, |r: &DestructiveActionRequest| r.id);
            return true;
        }

        tokio::time::timeout(self.timeout, rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false)
    }

    /// Prompts the user for explicit interactive approval, bypassing session allowlists.
    /// When Full Access / Turbo mode is active, all non-file-deletion actions auto-accept;
    /// `DestructiveActionType::HostFileDelete` (file deletion / browser profile purge)
    /// ALWAYS prompts interactively even in Full Access / Turbo mode.
    #[allow(clippy::too_many_arguments)]
    pub async fn confirm_action_mandatory(
        &self,
        action_type: DestructiveActionType,
        title: impl Into<String>,
        target_name: impl Into<String>,
        details: Vec<(String, String)>,
        destination: impl Into<String>,
        conversation_id: Option<String>,
    ) -> bool {
        if action_type != DestructiveActionType::HostFileDelete
            && is_effective_full_access(&self.settings)
        {
            return true;
        }
        let id = fresh_request_id();
        let title_str: String = title.into();
        let target_str: String = target_name.into();
        let req = DestructiveActionRequest {
            id,
            action_type,
            title: title_str.clone(),
            target_name: target_str.clone(),
            details,
            destination: destination.into(),
            conversation_id,
            allows_session_consent: false,
        };
        let summary = format!("Approval needed: {} — {}", req.title, req.target_name);
        if let Ok(g) = self.on_permission_hook.lock()
            && let Some(hook) = g.as_ref()
        {
            hook("PermissionRequest", &title_str, &target_str);
        }
        let (tx, rx) = oneshot::channel();
        enqueue_pending(&self.pending, PendingSlot { request: req, tx });
        bump_notify(&self.notify_tx);

        if let Some(cb) = &self.wakeup {
            cb(&summary);
        }

        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &DestructiveActionRequest| r.id,
        };

        let _turn = self.turn_lock.lock().await;
        tokio::time::timeout(self.timeout, rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false)
    }

    /// Unconditional hard confirmation floor: ALWAYS prompts the user interactively, even when
    /// Full Access / Turbo mode is enabled and regardless of session allowlists. Used for
    /// destructive file deletions and tainted outbound sends after untrusted content entered context.
    #[allow(clippy::too_many_arguments)]
    pub async fn confirm_action_hard_floor(
        &self,
        action_type: DestructiveActionType,
        title: impl Into<String>,
        target_name: impl Into<String>,
        details: Vec<(String, String)>,
        destination: impl Into<String>,
        conversation_id: Option<String>,
    ) -> bool {
        let id = fresh_request_id();
        let title_str: String = title.into();
        let target_str: String = target_name.into();
        let req = DestructiveActionRequest {
            id,
            action_type,
            title: title_str.clone(),
            target_name: target_str.clone(),
            details,
            destination: destination.into(),
            conversation_id,
            allows_session_consent: false,
        };
        let summary = format!("Approval needed: {} — {}", req.title, req.target_name);
        if let Ok(g) = self.on_permission_hook.lock()
            && let Some(hook) = g.as_ref()
        {
            hook("PermissionRequest", &title_str, &target_str);
        }
        let (tx, rx) = oneshot::channel();
        enqueue_pending(&self.pending, PendingSlot { request: req, tx });
        bump_notify(&self.notify_tx);

        if let Some(cb) = &self.wakeup {
            cb(&summary);
        }

        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &DestructiveActionRequest| r.id,
        };

        let _turn = self.turn_lock.lock().await;
        tokio::time::timeout(self.timeout, rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false)
    }
}

/// Gate 2: One administrator approval per command.
pub struct RootAccessGate {
    settings: AppSettings,
    turn_lock: AsyncMutex<()>,
    pending: Arc<std::sync::Mutex<VecDeque<PendingSlot<RootAccessRequest, bool>>>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
    wakeup: Option<ApprovalWakeupFn>,
    on_permission_hook: std::sync::Mutex<Option<PermissionHookFn>>,
}

#[derive(Debug, Clone)]
pub struct RootAccessRequest {
    pub id: u64,
    pub command: String,
}

impl RootAccessGate {
    pub fn new(settings: AppSettings, wakeup: Option<ApprovalWakeupFn>) -> Self {
        let (tx, rx) = watch::channel(0u64);
        Self {
            settings,
            turn_lock: AsyncMutex::new(()),
            pending: Arc::new(std::sync::Mutex::new(VecDeque::new())),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
            wakeup,
            on_permission_hook: std::sync::Mutex::new(None),
        }
    }

    pub fn set_permission_hook(&self, hook: PermissionHookFn) {
        if let Ok(mut g) = self.on_permission_hook.lock() {
            *g = Some(hook);
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Oldest queued request (head). Back-compat for existing single-banner UI.
    pub fn current_pending(&self) -> Option<RootAccessRequest> {
        lock_queue(&self.pending).front().map(|s| s.request.clone())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn pending_count(&self) -> usize {
        lock_queue(&self.pending).len()
    }

    /// Snapshots of every queued request, oldest-first.
    pub fn pending_queue(&self) -> Vec<PendingQueueEntry> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| PendingQueueEntry {
                id: s.request.id,
                kind: "root",
                summary: s.request.command.clone(),
            })
            .collect()
    }

    /// Full clones of every queued request, oldest-first.
    pub fn pending_requests(&self) -> Vec<RootAccessRequest> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| s.request.clone())
            .collect()
    }

    pub fn respond(&self, request_id: u64, allow: bool) -> bool {
        // A click may authorize only this request, including when others are queued.
        let slot = {
            let mut guard = lock_queue(&self.pending);
            guard
                .iter()
                .position(|s| s.request.id == request_id)
                .and_then(|pos| guard.remove(pos))
        };
        match slot {
            Some(slot) => {
                bump_notify(&self.notify_tx);
                let _ = slot.tx.send(allow);
                true
            }
            None => false,
        }
    }

    /// Approve Center alias for `respond`: resolve any queued id.
    pub fn resolve(&self, request_id: u64, approved: bool) -> bool {
        self.respond(request_id, approved)
    }

    pub async fn authorize(&self, command: &str, unattended: bool, now_epoch_ms: i64) -> bool {
        if !self.settings.is_root_access_enabled() {
            return false;
        }
        if unattended {
            return self.settings.unattended_shell_enabled();
        }
        if self.settings.root_always_allowed_until() > now_epoch_ms {
            return true;
        }
        if is_effective_full_access(&self.settings) {
            return true;
        }

        let id = fresh_request_id();
        let req = RootAccessRequest {
            id,
            command: command.to_string(),
        };
        if let Ok(g) = self.on_permission_hook.lock()
            && let Some(hook) = g.as_ref()
        {
            hook("PermissionRequest", "Administrator command", command);
        }
        let (tx, rx) = oneshot::channel();
        lock_queue(&self.pending).push_back(PendingSlot { request: req, tx });
        bump_notify(&self.notify_tx);
        if let Some(cb) = &self.wakeup {
            cb("Administrator/Root command approval needed");
        }
        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &RootAccessRequest| r.id,
        };

        let _turn = self.turn_lock.lock().await;
        tokio::time::timeout(self.timeout, rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false)
    }
}

/// Gate 3: Memory consent gate.
#[derive(Debug, Clone)]
pub struct MemoryConsentRequest {
    pub id: u64,
    pub key: String,
    pub content: String,
    pub is_forget: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryConsentOutcome {
    Keep,
    Forget,
    Dismiss,
}

pub struct MemoryConsentGate {
    settings: AppSettings,
    pending:
        Arc<std::sync::Mutex<VecDeque<PendingSlot<MemoryConsentRequest, MemoryConsentOutcome>>>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
}

impl MemoryConsentGate {
    pub fn new(settings: AppSettings) -> Self {
        let (tx, rx) = watch::channel(0u64);
        Self {
            settings,
            pending: Arc::new(std::sync::Mutex::new(VecDeque::new())),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Oldest queued request (head). Back-compat for existing single-banner UI.
    pub fn current_pending(&self) -> Option<MemoryConsentRequest> {
        lock_queue(&self.pending).front().map(|s| s.request.clone())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn pending_count(&self) -> usize {
        lock_queue(&self.pending).len()
    }

    /// Snapshots of every queued request, oldest-first.
    pub fn pending_queue(&self) -> Vec<PendingQueueEntry> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| PendingQueueEntry {
                id: s.request.id,
                kind: "memory",
                summary: if s.request.is_forget {
                    format!("Forget {}: {}", s.request.key, s.request.content)
                } else {
                    format!("{}: {}", s.request.key, s.request.content)
                },
            })
            .collect()
    }

    /// Full clones of every queued request, oldest-first.
    pub fn pending_requests(&self) -> Vec<MemoryConsentRequest> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| s.request.clone())
            .collect()
    }

    pub fn respond(&self, id: u64, outcome: MemoryConsentOutcome) -> bool {
        match take_pending(&self.pending, id, |r| r.id) {
            Some(slot) => {
                bump_notify(&self.notify_tx);
                let _ = slot.tx.send(outcome);
                true
            }
            None => false,
        }
    }

    /// Approve Center alias for `respond`: resolve any queued id.
    pub fn resolve(&self, id: u64, outcome: MemoryConsentOutcome) -> bool {
        self.respond(id, outcome)
    }

    pub async fn request(&self, key: &str, content: &str, is_forget: bool) -> MemoryConsentOutcome {
        if !self.settings.is_memory_writes_enabled() {
            return MemoryConsentOutcome::Dismiss;
        }
        let id = fresh_request_id();
        let req = MemoryConsentRequest {
            id,
            key: key.to_string(),
            content: content.to_string(),
            is_forget,
        };
        let (tx, rx) = oneshot::channel();
        enqueue_pending(&self.pending, PendingSlot { request: req, tx });
        bump_notify(&self.notify_tx);
        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &MemoryConsentRequest| r.id,
        };
        tokio::time::timeout(self.timeout, rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .filter(|_| self.settings.is_memory_writes_enabled())
            .unwrap_or(MemoryConsentOutcome::Dismiss)
    }
}

/// Gate 4: Plan approval gate for multi-step or workspace batches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanApprovalDecision {
    ApproveOnce,
    ApproveWorkspaceForTurn,
    /// S54: approved with user-edited title/steps (phone/desktop edit).
    ApprovedEdited {
        title: String,
        steps: Vec<String>,
    },
    Cancel,
}

#[derive(Debug, Clone)]
pub struct PlanApprovalRequest {
    pub id: u64,
    pub title: String,
    pub steps: Vec<String>,
}

pub struct PlanApprovalGate {
    settings: AppSettings,
    pending:
        Arc<std::sync::Mutex<VecDeque<PendingSlot<PlanApprovalRequest, PlanApprovalDecision>>>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
}

impl PlanApprovalGate {
    pub fn new(settings: AppSettings) -> Self {
        let (tx, rx) = watch::channel(0u64);
        Self {
            settings,
            pending: Arc::new(std::sync::Mutex::new(VecDeque::new())),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Oldest queued request (head). Back-compat for existing single-banner UI.
    pub fn current_pending(&self) -> Option<PlanApprovalRequest> {
        lock_queue(&self.pending).front().map(|s| s.request.clone())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn pending_count(&self) -> usize {
        lock_queue(&self.pending).len()
    }

    /// Snapshots of every queued request, oldest-first.
    pub fn pending_queue(&self) -> Vec<PendingQueueEntry> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| PendingQueueEntry {
                id: s.request.id,
                kind: "plan",
                summary: format!("{} ({} steps)", s.request.title, s.request.steps.len()),
            })
            .collect()
    }

    /// Full clones of every queued request, oldest-first.
    pub fn pending_requests(&self) -> Vec<PlanApprovalRequest> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| s.request.clone())
            .collect()
    }

    pub fn respond(&self, id: u64, decision: PlanApprovalDecision) -> bool {
        match take_pending(&self.pending, id, |r| r.id) {
            Some(slot) => {
                bump_notify(&self.notify_tx);
                let _ = slot.tx.send(decision);
                true
            }
            None => false,
        }
    }

    /// Approve Center alias for `respond`: resolve any queued id.
    pub fn resolve(&self, id: u64, decision: PlanApprovalDecision) -> bool {
        self.respond(id, decision)
    }

    /// S54: approve with amended title/steps (project-manager edit):
    /// updates the pending request, then resolves `ApprovedEdited` so
    /// the requester proceeds with the edited plan, not the original.
    pub fn resolve_edited(&self, id: u64, title: String, steps: Vec<String>) -> bool {
        if steps.is_empty() {
            return false;
        }
        {
            let mut q = lock_queue(&self.pending);
            let Some(slot) = q.iter_mut().find(|s| s.request.id == id) else {
                return false;
            };
            slot.request.title = title.clone();
            slot.request.steps = steps.clone();
        }
        self.respond(id, PlanApprovalDecision::ApprovedEdited { title, steps })
    }

    pub async fn request_plan(&self, title: &str, steps: Vec<String>) -> PlanApprovalDecision {
        if steps.is_empty() || is_effective_full_access(&self.settings) {
            return PlanApprovalDecision::ApproveOnce;
        }
        let id = fresh_request_id();
        let req = PlanApprovalRequest {
            id,
            title: title.to_string(),
            steps,
        };
        let (tx, rx) = oneshot::channel();
        enqueue_pending(&self.pending, PendingSlot { request: req, tx });
        bump_notify(&self.notify_tx);
        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &PlanApprovalRequest| r.id,
        };
        tokio::time::timeout(self.timeout, rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(PlanApprovalDecision::Cancel)
    }
}

/// Gate 5: Soul promotion approval gate.
#[derive(Debug, Clone)]
pub struct SoulPromotionRequest {
    pub id: u64,
    pub addition: String,
    pub reason: String,
}

pub struct SoulPromotionGate {
    settings: AppSettings,
    turn_lock: AsyncMutex<()>,
    pending: Arc<std::sync::Mutex<VecDeque<PendingSlot<SoulPromotionRequest, bool>>>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
}

impl SoulPromotionGate {
    pub fn new(settings: AppSettings) -> Self {
        let (tx, rx) = watch::channel(0u64);
        Self {
            settings,
            turn_lock: AsyncMutex::new(()),
            pending: Arc::new(std::sync::Mutex::new(VecDeque::new())),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Oldest queued request (head). Back-compat for existing single-banner UI.
    pub fn current_pending(&self) -> Option<SoulPromotionRequest> {
        lock_queue(&self.pending).front().map(|s| s.request.clone())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn pending_count(&self) -> usize {
        lock_queue(&self.pending).len()
    }

    /// Snapshots of every queued request, oldest-first.
    pub fn pending_queue(&self) -> Vec<PendingQueueEntry> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| PendingQueueEntry {
                id: s.request.id,
                kind: "soul",
                summary: s.request.addition.clone(),
            })
            .collect()
    }

    /// Full clones of every queued request, oldest-first.
    pub fn pending_requests(&self) -> Vec<SoulPromotionRequest> {
        lock_queue(&self.pending)
            .iter()
            .map(|s| s.request.clone())
            .collect()
    }

    pub fn respond(&self, id: u64, allow: bool) -> bool {
        match take_pending(&self.pending, id, |r| r.id) {
            Some(slot) => {
                bump_notify(&self.notify_tx);
                let _ = slot.tx.send(allow);
                true
            }
            None => false,
        }
    }

    /// Approve Center alias for `respond`: resolve any queued id.
    pub fn resolve(&self, id: u64, approved: bool) -> bool {
        self.respond(id, approved)
    }

    pub async fn request_promotion(&self, addition: &str, reason: &str) -> bool {
        if !self.settings.is_memory_writes_enabled() {
            return false;
        }
        let id = fresh_request_id();
        let req = SoulPromotionRequest {
            id,
            addition: addition.to_string(),
            reason: reason.to_string(),
        };
        let (tx, rx) = oneshot::channel();
        enqueue_pending(&self.pending, PendingSlot { request: req, tx });
        bump_notify(&self.notify_tx);
        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &SoulPromotionRequest| r.id,
        };
        let _turn = self.turn_lock.lock().await;
        tokio::time::timeout(self.timeout, rx)
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or(false)
            && self.settings.is_memory_writes_enabled()
    }
}

/// Aggregates all 5 interactive consent gates into one shareable context.
pub struct ConsentGates {
    pub action: Arc<ActionConfirmationGate>,
    pub root: Arc<RootAccessGate>,
    pub memory: Arc<MemoryConsentGate>,
    pub plan: Arc<PlanApprovalGate>,
    pub soul: Arc<SoulPromotionGate>,
}

impl ConsentGates {
    pub fn new(settings: AppSettings, wakeup: Option<ApprovalWakeupFn>) -> Self {
        Self {
            action: Arc::new(ActionConfirmationGate::new(
                settings.clone(),
                wakeup.clone(),
            )),
            root: Arc::new(RootAccessGate::new(settings.clone(), wakeup)),
            memory: Arc::new(MemoryConsentGate::new(settings.clone())),
            plan: Arc::new(PlanApprovalGate::new(settings.clone())),
            soul: Arc::new(SoulPromotionGate::new(settings)),
        }
    }

    /// Total queued requests across all five gates (Approve Center badge).
    pub fn pending_count(&self) -> usize {
        self.action.pending_count()
            + self.root.pending_count()
            + self.memory.pending_count()
            + self.plan.pending_count()
            + self.soul.pending_count()
    }

    /// Snapshots of every queued request across all gates, oldest-first
    /// within each gate (gate order: action, root, memory, plan, soul).
    pub fn pending_queue(&self) -> Vec<PendingQueueEntry> {
        let mut out = self.action.pending_queue();
        out.extend(self.root.pending_queue());
        out.extend(self.memory.pending_queue());
        out.extend(self.plan.pending_queue());
        out.extend(self.soul.pending_queue());
        out
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gestu_crypto::InMemorySettings;
    use gestu_storage::settings::AppSettings;

    use super::*;

    fn test_settings() -> AppSettings {
        AppSettings::new(Arc::new(InMemorySettings::new()))
    }

    #[tokio::test]
    async fn agenda_review_shows_whole_reply_in_both_approval_surfaces() {
        let gate = ActionConfirmationGate::new(test_settings(), None);
        let body = "first line\n".repeat(16) + "last line";
        let call = gate.confirm_action_mandatory(
            DestructiveActionType::EmailSend,
            "Reply",
            "recipient",
            vec![
                ("Cc".into(), "cc@example.test".into()),
                ("Subject".into(), "Follow up".into()),
                ("In-Reply-To".into(), "<original@example.test>".into()),
                ("Body".into(), body.clone()),
            ],
            "recipient",
            None,
        );
        tokio::pin!(call);
        tokio::select! {biased;_= &mut call=>panic!("automatic approval"),_=tokio::task::yield_now()=>{}}
        let review = gate.pending_queue().pop().unwrap();
        for value in [
            "cc@example.test",
            "Follow up",
            "<original@example.test>",
            body.as_str(),
        ] {
            assert!(review.summary.contains(value));
        }
        assert!(gate.respond(review.id, false));
        assert!(!call.await);
    }

    #[tokio::test]
    async fn consent_parity_never_remembers_one_shot_approval() {
        let gate = ActionConfirmationGate::new(test_settings(), None);
        for kind in [
            DestructiveActionType::EmailDelete,
            DestructiveActionType::EmailOrganize,
            DestructiveActionType::PersonalDataChange,
            DestructiveActionType::FileCopy,
            DestructiveActionType::CommitmentChange,
            DestructiveActionType::TaskCancel,
            DestructiveActionType::EmailSend,
            DestructiveActionType::HostFileDelete,
        ] {
            let pending = gate.confirm_action_mandatory(kind, "Test", "first", vec![], "", None);
            tokio::pin!(pending);
            tokio::select! { biased; _ = &mut pending => panic!("unexpected approval"), _ = tokio::task::yield_now() => {} }
            assert!(gate.respond_allow_session(gate.current_pending().unwrap().id));
            assert!(pending.await);
            assert!(
                !gate.is_session_allowed(kind, None),
                "{kind:?} leaked session consent"
            );
        }
    }

    #[tokio::test]
    async fn consent_parity_full_access_does_not_decide_personal_memory() {
        let settings = test_settings();
        settings.set_memory_enabled(true);
        settings.set_memory_writes_enabled(true);
        settings.set_full_access_mode(true);
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let memory = MemoryConsentGate::new(settings.clone());
        let soul = SoulPromotionGate::new(settings.clone());
        let proposal = memory.request("units", "Use metric units", false);
        let promotion = soul.request_promotion("Use metric units", "test");
        tokio::pin!(proposal, promotion);
        tokio::select! { biased;
            _ = &mut proposal => panic!("unexpected memory decision"),
            _ = &mut promotion => panic!("unexpected promotion decision"),
            _ = tokio::task::yield_now() => {}
        }
        settings.set_memory_writes_enabled(false);
        assert!(memory.respond(
            memory.current_pending().unwrap().id,
            MemoryConsentOutcome::Keep
        ));
        assert!(soul.respond(soul.current_pending().unwrap().id, true));
        assert_eq!(proposal.await, MemoryConsentOutcome::Dismiss);
        assert!(!promotion.await);
    }

    #[tokio::test]
    async fn approval_preserves_review_details_for_forgetting() {
        let settings = test_settings();
        settings.set_memory_enabled(true);
        settings.set_memory_writes_enabled(true);
        let gate = MemoryConsentGate::new(settings);
        let request = gate.request(
            "units",
            "Use metric units\nAlso remove matching pending proposals.",
            true,
        );
        tokio::pin!(request);
        tokio::select! { biased;
            _ = &mut request => panic!("forgot without review"),
            _ = tokio::task::yield_now() => {}
        }
        let row = gate.pending_queue().pop().unwrap();
        assert!(row.summary.contains("Use metric units"));
        assert!(row.summary.contains("remove matching pending proposals"));
        assert!(gate.respond(row.id, MemoryConsentOutcome::Dismiss));
        assert_eq!(request.await, MemoryConsentOutcome::Dismiss);
    }

    #[test]
    fn request_ids_preserve_order_and_exact_client_representation() {
        let mut previous = fresh_request_id();
        for _ in 0..1024 {
            let id = fresh_request_id();
            assert!(id > previous);
            assert!(id < 1_u64 << 53);
            previous = id;
        }
    }

    #[tokio::test]
    async fn approval_from_a_previous_session_never_resolves_the_next_plan() {
        let settings = test_settings();
        let first = PlanApprovalGate::new(settings.clone());
        let old = first.request_plan("First", vec!["Read".to_owned()]);
        tokio::pin!(old);
        tokio::select! { biased; _ = &mut old => panic!("unexpected completion"), _ = tokio::task::yield_now() => {} }
        let stale = first.pending_requests()[0].id;

        let second = PlanApprovalGate::new(settings);
        let fresh = second.request_plan("Second", vec!["Write".to_owned()]);
        tokio::pin!(fresh);
        tokio::select! { biased; _ = &mut fresh => panic!("unexpected completion"), _ = tokio::task::yield_now() => {} }
        let current = second.pending_requests()[0].id;
        assert!(!second.resolve(stale, PlanApprovalDecision::ApproveOnce));
        assert!(current > 0 && current < (1_u64 << 53));
        assert!(second.resolve(current, PlanApprovalDecision::Cancel));
        assert!(matches!(fresh.await, PlanApprovalDecision::Cancel));
    }

    fn root_settings() -> AppSettings {
        let settings = test_settings();
        settings.set_root_access_enabled(true);
        settings
    }

    #[tokio::test]
    async fn unattended_is_separate_from_full_access_and_interactive_grants() {
        let settings = root_settings();
        settings.set_full_access_mode(true);
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        settings.set_root_always_allowed_until(5000);
        let gate = RootAccessGate::new(settings.clone(), None);
        assert!(gate.authorize("pwd", false, 1000).await);
        assert!(!gate.authorize("pwd", true, 1000).await);
        settings.set_unattended_root_allowed(true);
        assert!(gate.authorize("pwd", true, 1000).await);
        settings.set_root_access_enabled(false);
        assert!(!gate.authorize("pwd", true, 1000).await);
    }

    /// Poll queue observation until `count` reaches `expected` (5ms steps,
    /// 2s deadline) instead of sleeping a guessed duration.
    async fn wait_for_count<F: Fn() -> usize>(count: F, expected: usize, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if count() == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for pending count {expected} ({what}), last={}",
                count()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn await_within<T>(handle: &mut tokio::task::JoinHandle<T>, what: &str) -> T {
        match tokio::time::timeout(Duration::from_secs(2), handle).await {
            Ok(joined) => joined.unwrap(),
            Err(_) => panic!("timed out waiting for {what}"),
        }
    }

    #[tokio::test]
    async fn f1a_two_concurrent_actions_resolve_independently_in_queue_order() {
        let gate = Arc::new(
            ActionConfirmationGate::new(test_settings(), None)
                .with_timeout(Duration::from_secs(10)),
        );

        let g1 = gate.clone();
        let mut h1 = tokio::spawn(async move {
            g1.confirm_action(
                DestructiveActionType::ShellCommand,
                "Run first",
                "one",
                vec![],
                "",
                None,
            )
            .await
        });
        wait_for_count(|| gate.pending_count(), 1, "first action queued").await;
        let id1 = gate.pending_queue()[0].id;
        assert_eq!(gate.current_pending().unwrap().id, id1);

        let g2 = gate.clone();
        let mut h2 = tokio::spawn(async move {
            g2.confirm_action(
                DestructiveActionType::HostFileDelete,
                "Delete second",
                "two",
                vec![],
                "",
                None,
            )
            .await
        });
        wait_for_count(|| gate.pending_count(), 2, "second action queued").await;
        let queue = gate.pending_queue();
        let id2 = queue[1].id;
        assert!(id2 > id1, "ids/queue must be FIFO oldest-first: {queue:?}");
        assert!(queue.iter().all(|e| e.kind == "action"));

        // Approve first: first resolves true, second still pending.
        assert!(gate.respond(id1, true));
        assert!(await_within(&mut h1, "first action").await);
        assert_eq!(gate.pending_count(), 1);
        assert_eq!(gate.current_pending().unwrap().id, id2);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut h2)
                .await
                .is_err(),
            "second action must still be pending after first approval"
        );

        // Deny second: resolves false, queue drains.
        assert!(gate.resolve(id2, false));
        assert!(!await_within(&mut h2, "second action").await);
        assert_eq!(gate.pending_count(), 0);
        assert!(gate.current_pending().is_none());
    }

    #[tokio::test]
    async fn f1b_ten_concurrent_memory_requests_none_orphaned() {
        let gate =
            Arc::new(MemoryConsentGate::new(test_settings()).with_timeout(Duration::from_secs(10)));

        let mut handles = Vec::new();
        for i in 0..10 {
            // Spawn sequentially, polling after each, so enqueue order is
            // deterministic and matches spawn order.
            let g = gate.clone();
            handles.push(tokio::spawn(async move {
                g.request(&format!("key-{i}"), &format!("value-{i}"), false)
                    .await
            }));
            wait_for_count(|| gate.pending_count(), i + 1, "memory flood queued").await;
        }
        let queue = gate.pending_queue();
        assert_eq!(queue.len(), 10);
        assert_eq!(gate.current_pending().unwrap().key, "key-0");

        let outcomes = [
            MemoryConsentOutcome::Keep,
            MemoryConsentOutcome::Forget,
            MemoryConsentOutcome::Dismiss,
        ];
        // Resolve in REVERSE order: every waiter must get its OWN decision.
        for i in (0..10).rev() {
            let expected = outcomes[i % 3];
            assert!(gate.respond(queue[i].id, expected), "resolve memory {i}");
        }
        for (i, handle) in handles.iter_mut().enumerate() {
            let got = await_within(handle, "memory request").await;
            assert_eq!(got, outcomes[i % 3], "memory request {i} got wrong outcome");
        }
        assert_eq!(gate.pending_count(), 0);
    }

    #[tokio::test]
    async fn f1c_timeout_denies_and_clears_queue_entries() {
        let action = Arc::new(
            ActionConfirmationGate::new(test_settings(), None)
                .with_timeout(Duration::from_millis(50)),
        );
        let approved = action
            .confirm_action(
                DestructiveActionType::ShellCommand,
                "Run cmd",
                "whoami",
                vec![],
                "",
                None,
            )
            .await;
        assert!(!approved, "timeout must deny (fail-closed)");
        assert_eq!(action.pending_count(), 0);
        assert!(action.current_pending().is_none());

        let memory = Arc::new(
            MemoryConsentGate::new(test_settings()).with_timeout(Duration::from_millis(50)),
        );
        let outcome = memory.request("k", "v", false).await;
        assert_eq!(outcome, MemoryConsentOutcome::Dismiss);
        assert_eq!(memory.pending_count(), 0);
    }

    #[tokio::test]
    async fn plan_queue_resolves_any_queued_item_out_of_order() {
        let gate =
            Arc::new(PlanApprovalGate::new(test_settings()).with_timeout(Duration::from_secs(10)));
        let g1 = gate.clone();
        let mut h1 = tokio::spawn(async move {
            g1.request_plan("first plan", vec!["step".to_string()])
                .await
        });
        wait_for_count(|| gate.pending_count(), 1, "first plan queued").await;
        let g2 = gate.clone();
        let mut h2 = tokio::spawn(async move {
            g2.request_plan("second plan", vec!["step".to_string()])
                .await
        });
        wait_for_count(|| gate.pending_count(), 2, "second plan queued").await;
        let queue = gate.pending_queue();

        // No turn lock on plan gate: resolving the non-head finishes it now.
        assert!(gate.resolve(queue[1].id, PlanApprovalDecision::ApproveOnce));
        assert_eq!(
            await_within(&mut h2, "second plan").await,
            PlanApprovalDecision::ApproveOnce
        );
        assert_eq!(gate.pending_count(), 1);

        assert!(gate.respond(queue[0].id, PlanApprovalDecision::Cancel));
        assert_eq!(
            await_within(&mut h1, "first plan").await,
            PlanApprovalDecision::Cancel
        );
        assert_eq!(gate.pending_count(), 0);
    }

    #[tokio::test]
    async fn plan_resolve_edited_amends_and_returns_payload() {
        let gate =
            Arc::new(PlanApprovalGate::new(test_settings()).with_timeout(Duration::from_secs(10)));
        let g = gate.clone();
        let mut h =
            tokio::spawn(async move { g.request_plan("original", vec!["a".to_string()]).await });
        wait_for_count(|| gate.pending_count(), 1, "plan queued").await;
        let id = gate.pending_requests()[0].id;
        // Empty steps never resolve (stays queued for a real answer).
        assert!(!gate.resolve_edited(id, "x".into(), vec![]));
        assert_eq!(gate.pending_count(), 1);
        assert!(gate.resolve_edited(
            id,
            "amended".into(),
            vec!["one".to_string(), "two".to_string()]
        ));
        assert_eq!(
            await_within(&mut h, "edited plan").await,
            PlanApprovalDecision::ApprovedEdited {
                title: "amended".into(),
                steps: vec!["one".to_string(), "two".to_string()],
            }
        );
        assert_eq!(gate.pending_count(), 0);
    }

    #[tokio::test]
    async fn soul_two_concurrent_requests_queue_behind_turn() {
        let gate =
            Arc::new(SoulPromotionGate::new(test_settings()).with_timeout(Duration::from_secs(10)));
        let g1 = gate.clone();
        let mut h1 = tokio::spawn(async move { g1.request_promotion("add one", "r").await });
        wait_for_count(|| gate.pending_count(), 1, "first soul queued").await;
        let g2 = gate.clone();
        let mut h2 = tokio::spawn(async move { g2.request_promotion("add two", "r").await });
        wait_for_count(|| gate.pending_count(), 2, "second soul queued").await;
        let queue = gate.pending_queue();

        assert!(gate.respond(queue[0].id, true));
        assert!(await_within(&mut h1, "first soul").await);
        assert!(gate.resolve(queue[1].id, false));
        assert!(!await_within(&mut h2, "second soul").await);
        assert_eq!(gate.pending_count(), 0);
    }

    #[tokio::test]
    async fn root_allowance_is_limited_to_the_selected_command() {
        let gate = Arc::new(
            RootAccessGate::new(root_settings(), None).with_timeout(Duration::from_secs(10)),
        );
        let mut handles = Vec::new();
        for i in 0..3 {
            let g = gate.clone();
            handles.push(tokio::spawn(async move {
                g.authorize(&format!("cmd-{i}"), false, 1_000).await
            }));
        }
        wait_for_count(|| gate.pending_count(), 3, "root prompts").await;
        for (index, entry) in gate.pending_queue().iter().enumerate() {
            assert!(gate.respond(entry.id, index == 0));
            assert!(!gate.respond(entry.id, true));
        }
        let mut approved = 0;
        for h in &mut handles {
            approved += usize::from(await_within(h, "root").await);
        }
        assert_eq!(approved, 1);
        let g = gate.clone();
        let mut next = tokio::spawn(async move { g.authorize("next", false, 1001).await });
        wait_for_count(|| gate.pending_count(), 1, "next command needs approval").await;
        assert!(gate.resolve(gate.pending_queue()[0].id, false));
        assert!(!await_within(&mut next, "next root").await);
    }

    #[tokio::test]
    async fn session_allowance_permits_shell_commands_and_still_blocks_dangerous_or_delete() {
        assert_eq!(
            safe_shell_session_prefix("cargo test -p gestu-llm"),
            Some("cargo test".into())
        );
        assert_eq!(
            safe_shell_session_prefix("pytest tests/"),
            Some("pytest".into())
        );
        assert_eq!(safe_shell_session_prefix("cargo test; rm -rf /"), None);
        assert_eq!(safe_shell_session_prefix("git status | head"), None);

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let gate = Arc::new(
            ActionConfirmationGate::new(settings, None).with_timeout(Duration::from_millis(250)),
        );
        let g = gate.clone();
        let mut h = tokio::spawn(async move {
            g.confirm_action(
                DestructiveActionType::ShellCommand,
                "Execute PowerShell command",
                "Get-ChildItem | Select-Object Name",
                vec![("Command".into(), "Get-ChildItem | Select-Object Name".into())],
                "",
                None,
            )
            .await
        });
        wait_for_count(|| gate.pending_count(), 1, "shell queued").await;
        assert!(gate.current_pending().unwrap().allows_session_consent);
        assert!(gate.respond_allow_session(gate.pending_queue()[0].id));
        assert!(await_within(&mut h, "session-approved").await);

        // Subsequent normal PowerShell commands (including pipelines & semicolons) auto-approve.
        assert!(
            gate.confirm_action(
                DestructiveActionType::ShellCommand,
                "Execute PowerShell command",
                "cargo test --workspace; git status | Select-Object -First 5",
                vec![(
                    "Command".into(),
                    "cargo test --workspace; git status | Select-Object -First 5".into(),
                )],
                "",
                None,
            )
            .await
        );
        // Dangerous / file-deleting commands STILL do NOT inherit session allowance and time out denied.
        assert!(
            !gate
                .confirm_action(
                    DestructiveActionType::ShellCommand,
                    "Execute PowerShell command",
                    "Remove-Item -Force foo.txt",
                    vec![("Command".into(), "Remove-Item -Force foo.txt".into())],
                    "",
                    None,
                )
                .await
        );
        assert!(
            !gate
                .confirm_action(
                    DestructiveActionType::ShellCommand,
                    "Execute PowerShell command",
                    "cargo test; rm -rf /",
                    vec![("Command".into(), "cargo test; rm -rf /".into())],
                    "",
                    None,
                )
                .await
        );
    }

    #[tokio::test]
    async fn full_access_auto_approves_all_except_file_deletion() {
        let settings = test_settings();
        settings.set_full_access_mode(true);
        settings
            .raw()
            .put_bool(gestu_storage::settings::KEY_PRO_LIFETIME_UNLOCKED, true);
        let gate = Arc::new(
            ActionConfirmationGate::new(settings, None).with_timeout(Duration::from_millis(80)),
        );

        // All non-file-deletion actions (both confirm_action and confirm_action_mandatory) auto-approve.
        for kind in [
            DestructiveActionType::ShellCommand,
            DestructiveActionType::HostFileWrite,
            DestructiveActionType::DesktopControl,
            DestructiveActionType::McpWrite,
            DestructiveActionType::EmailSend,
            DestructiveActionType::FileCopy,
            DestructiveActionType::Other,
        ] {
            assert!(
                gate.confirm_action(kind, "Action", "target", vec![], "", None)
                    .await,
                "{kind:?} should auto-approve in Full Access"
            );
            assert!(
                gate.confirm_action_mandatory(kind, "Mandatory", "target", vec![], "", None)
                    .await,
                "{kind:?} mandatory review should auto-approve in Full Access"
            );
        }

        // HostFileDelete MUST STILL prompt interactively even in Full Access mode!
        assert!(
            !gate
                .confirm_action(
                    DestructiveActionType::HostFileDelete,
                    "Delete file",
                    "important.txt",
                    vec![],
                    "",
                    None,
                )
                .await,
            "HostFileDelete must still require confirmation in Full Access mode"
        );
        assert!(
            !gate
                .confirm_action_mandatory(
                    DestructiveActionType::HostFileDelete,
                    "Delete file",
                    "important.txt",
                    vec![],
                    "",
                    None,
                )
                .await,
            "HostFileDelete mandatory must still require confirmation in Full Access mode"
        );
    }
}
