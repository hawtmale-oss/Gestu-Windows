use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use gestu_storage::settings::AppSettings;
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};

pub const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_secs(120);

/// Returns true only when Full-Access / Turbo mode is both turned on in settings AND permitted
/// by the user's current plan (`ProFeature::FullAccessMode` requires Gestu Pro).
fn is_effective_full_access(settings: &AppSettings) -> bool {
    settings.is_full_access_mode()
        && !gestu_llm::pro::is_feature_locked_now(
            gestu_llm::pro::ProFeature::FullAccessMode,
            settings,
        )
}

/// Session allowance granted by one approved root request. Preserved from the
/// single-slot implementation: a single approval stores this value (it does
/// not add to any remainder) and later root calls reserve from it via CAS.
pub const ROOT_SESSION_ALLOWANCE: i64 = 3;

pub type ApprovalWakeupFn = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DestructiveActionType {
    TaskCancel,
    HostFileWrite,
    HostFileDelete,
    ShellCommand,
    DesktopControl,
    McpWrite,
    EmailSend,
    EmailDelete,
    DeviceToggle,
    Other,
}

impl DestructiveActionType {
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
    next_id: AtomicU64,
    pending: Arc<std::sync::Mutex<VecDeque<PendingSlot<DestructiveActionRequest, bool>>>>,
    session_allowed_types: std::sync::Mutex<std::collections::HashSet<DestructiveActionType>>,
    session_allowed_shell_prefixes: std::sync::Mutex<std::collections::HashSet<String>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
    wakeup: Option<ApprovalWakeupFn>,
}

/// Extracts a safe command prefix (binary + optional subcommand, e.g. `"cargo test"`,
/// `"git status"`, `"pytest"`) for session-wide shell allowlisting. Returns `None` if the
/// command contains shell chaining/redirection operators so allowing `"cargo test"` never
/// silently permits `"cargo test; rm -rf ..."`.
pub fn safe_shell_session_prefix(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty()
        || trimmed.contains(';')
        || trimmed.contains('|')
        || trimmed.contains('&')
        || trimmed.contains('>')
        || trimmed.contains('<')
        || trimmed.contains("$(")
        || trimmed.contains('`')
        || trimmed.contains('\n')
    {
        return None;
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    let first = parts.first()?.to_ascii_lowercase();
    if matches!(
        first.as_str(),
        "cargo" | "git" | "npm" | "npx" | "pnpm" | "yarn" | "bun" | "dotnet" | "go" | "uv" | "pip"
    ) && let Some(sub) = parts.get(1)
        && !sub.starts_with('-')
    {
        return Some(format!("{first} {}", sub.to_ascii_lowercase()));
    }
    Some(first)
}

impl ActionConfirmationGate {
    pub fn new(settings: AppSettings, wakeup: Option<ApprovalWakeupFn>) -> Self {
        let (tx, rx) = watch::channel(0u64);
        Self {
            settings,
            turn_lock: AsyncMutex::new(()),
            next_id: AtomicU64::new(1),
            pending: Arc::new(std::sync::Mutex::new(VecDeque::new())),
            session_allowed_types: std::sync::Mutex::new(std::collections::HashSet::new()),
            session_allowed_shell_prefixes: std::sync::Mutex::new(std::collections::HashSet::new()),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
            wakeup,
        }
    }

    pub fn is_session_allowed(&self, action_type: DestructiveActionType, command_hint: Option<&str>) -> bool {
        if action_type == DestructiveActionType::ShellCommand {
            if let Some(cmd) = command_hint
                && let Some(prefix) = safe_shell_session_prefix(cmd)
            {
                return self
                    .session_allowed_shell_prefixes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .contains(&prefix);
            }
            return false;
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
    /// - For shell commands without chaining/redirection, remembers the binary/subcommand prefix
    ///   (e.g. `cargo test`).
    /// - For file writes / browser actions / MCP writes, remembers that `DestructiveActionType`.
    /// - Destructive deletions and outbound emails stay per-call (approves this request only).
    pub fn respond_allow_session(&self, request_id: u64) -> bool {
        let Some(slot) = take_pending(&self.pending, request_id, |r| r.id) else {
            return false;
        };
        match slot.request.action_type {
            DestructiveActionType::ShellCommand => {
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
            DestructiveActionType::HostFileDelete | DestructiveActionType::EmailSend => {
                // High-impact irreversible actions never auto-allow for the entire session.
            }
            other => {
                self.session_allowed_types
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(other);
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
                    s.request.title, s.request.target_name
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

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = DestructiveActionRequest {
            id,
            action_type,
            title: title.into(),
            target_name: target_str,
            details,
            destination: destination.into(),
            conversation_id,
        };
        let summary = format!("Approval needed: {} — {}", req.title, req.target_name);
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

    /// Always prompts the user for explicit interactive approval, bypassing `full_access_mode`
    /// and session allowlists. Used for irreversible destructive actions such as purging
    /// browser profiles (cookies, logins, storage, and profile data on disk).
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
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = DestructiveActionRequest {
            id,
            action_type,
            title: title.into(),
            target_name: target_name.into(),
            details,
            destination: destination.into(),
            conversation_id,
        };
        let summary = format!("Approval needed: {} — {}", req.title, req.target_name);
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

/// Gate 2: Root/Admin elevation confirmation & session allowance gate.
pub struct RootAccessGate {
    settings: AppSettings,
    turn_lock: AsyncMutex<()>,
    next_id: AtomicU64,
    remaining_session: AtomicI64,
    pending: Arc<std::sync::Mutex<VecDeque<PendingSlot<RootAccessRequest, bool>>>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
    wakeup: Option<ApprovalWakeupFn>,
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
            next_id: AtomicU64::new(1),
            remaining_session: AtomicI64::new(0),
            pending: Arc::new(std::sync::Mutex::new(VecDeque::new())),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
            wakeup,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Remaining session allowance (never negative by construction: the CAS
    /// reserve loop only decrements a strictly positive value).
    pub fn remaining_session_allowance(&self) -> i64 {
        self.remaining_session.load(Ordering::SeqCst)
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
        // Take the slot AND reset the allowance while holding the queue lock,
        // so a concurrent `authorize` CAS-reserve cannot be lost between the
        // take and the store (which would over-draw the budget).
        let slot = {
            let mut guard = lock_queue(&self.pending);
            match guard.iter().position(|s| s.request.id == request_id) {
                Some(pos) => {
                    let slot = guard.remove(pos);
                    if allow {
                        self.remaining_session
                            .store(ROOT_SESSION_ALLOWANCE, Ordering::SeqCst);
                    }
                    slot
                }
                None => None,
            }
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

    /// Atomically reserve one session-allowance unit via CAS loop.
    /// Callers hold the queue lock, so the check-and-reserve is atomic with
    /// respect to queue insertion below and to `respond`'s allowance reset.
    fn try_reserve_session_allowance(&self) -> bool {
        loop {
            let cur = self.remaining_session.load(Ordering::SeqCst);
            if cur <= 0 {
                return false;
            }
            if self
                .remaining_session
                .compare_exchange(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return true;
            }
        }
    }

    pub async fn authorize(&self, command: &str, unattended: bool, now_epoch_ms: i64) -> bool {
        if !self.settings.is_root_access_enabled() {
            return false;
        }
        if self.settings.root_always_allowed_until() > now_epoch_ms {
            return true;
        }
        if unattended {
            return self.settings.is_unattended_root_allowed();
        }
        if is_effective_full_access(&self.settings) {
            return true;
        }

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = RootAccessRequest {
            id,
            command: command.to_string(),
        };
        let (tx, rx) = oneshot::channel();
        {
            // Check-and-reserve (CAS) and queue insertion happen under the
            // same queue-lock hold: no window where a concurrent grant or
            // reserve can be lost or double-spent.
            let mut guard = lock_queue(&self.pending);
            if self.try_reserve_session_allowance() {
                return true;
            }
            guard.push_back(PendingSlot { request: req, tx });
        }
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
        // A preceding approval may have granted allowance while this caller
        // was queued behind the turn lock: re-reserve atomically (still
        // under the queue lock) before prompting.
        {
            let mut guard = lock_queue(&self.pending);
            let still_queued = guard.iter().any(|s| s.request.id == id);
            if still_queued && self.try_reserve_session_allowance() {
                guard.retain(|s| s.request.id != id);
                return true;
            }
        }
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
    next_id: AtomicU64,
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
            next_id: AtomicU64::new(1),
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
                    format!("Forget memory: {}", s.request.key)
                } else {
                    format!("Remember memory: {}: {}", s.request.key, s.request.content)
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
        if is_effective_full_access(&self.settings) {
            return if is_forget {
                MemoryConsentOutcome::Forget
            } else {
                MemoryConsentOutcome::Keep
            };
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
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
            .unwrap_or(MemoryConsentOutcome::Dismiss)
    }
}

/// Gate 4: Plan approval gate for multi-step or workspace batches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanApprovalDecision {
    ApproveOnce,
    ApproveWorkspaceForTurn,
    /// S54: approved with user-edited title/steps (phone/desktop edit).
    ApprovedEdited { title: String, steps: Vec<String> },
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
    next_id: AtomicU64,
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
            next_id: AtomicU64::new(1),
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
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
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
    next_id: AtomicU64,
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
            next_id: AtomicU64::new(1),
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
        if is_effective_full_access(&self.settings) {
            return true;
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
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

    fn root_settings() -> AppSettings {
        let settings = test_settings();
        settings.set_root_access_enabled(true);
        settings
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
        let mut h = tokio::spawn(async move {
            g.request_plan("original", vec!["a".to_string()]).await
        });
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
    async fn root_allowance_concurrent_reserve_never_overdraws() {
        let gate = Arc::new(
            RootAccessGate::new(root_settings(), None).with_timeout(Duration::from_secs(10)),
        );
        gate.remaining_session.store(3, Ordering::SeqCst);

        let mut handles = Vec::new();
        for i in 0..6 {
            let g = gate.clone();
            handles.push(tokio::spawn(async move {
                g.authorize(&format!("cmd-{i}"), false, 1_000).await
            }));
        }
        // Exactly the 3 allowance units are reserved; the rest queue. The
        // queue only reaches 3 once the counter has hit 0.
        wait_for_count(
            || gate.pending_count(),
            3,
            "3 root requests queued over budget",
        )
        .await;
        assert_eq!(gate.remaining_session_allowance(), 0);

        for entry in gate.pending_queue() {
            assert!(gate.respond(entry.id, false));
        }
        let mut granted = 0;
        for handle in handles.iter_mut() {
            if await_within(handle, "root authorize").await {
                granted += 1;
            }
        }
        assert_eq!(granted, 3, "at most the 3-grant budget may be granted");
        assert_eq!(gate.pending_count(), 0);
        assert!(
            gate.remaining_session_allowance() >= 0,
            "counter must never go negative"
        );
        assert_eq!(gate.remaining_session_allowance(), 0);
    }

    #[tokio::test]
    async fn root_single_approval_grants_three_then_exhausts() {
        let gate = Arc::new(
            RootAccessGate::new(root_settings(), None).with_timeout(Duration::from_secs(10)),
        );

        let g = gate.clone();
        let mut h = tokio::spawn(async move { g.authorize("deploy", false, 1_000).await });
        wait_for_count(|| gate.pending_count(), 1, "root prompt queued").await;
        let id = gate.pending_queue()[0].id;
        assert!(gate.respond(id, true));
        assert!(await_within(&mut h, "approved root").await);
        // Existing semantics preserved: one approval stores a 3-unit allowance
        // (the approving call itself does not consume one).
        assert_eq!(gate.remaining_session_allowance(), ROOT_SESSION_ALLOWANCE);

        for _ in 0..3 {
            assert!(gate.authorize("next", false, 1_000).await);
        }
        assert_eq!(gate.remaining_session_allowance(), 0);

        // Budget exhausted: next call queues for approval again (fail-closed
        // while pending), and a denial does not replenish anything.
        let g = gate.clone();
        let mut h = tokio::spawn(async move { g.authorize("overflow", false, 1_000).await });
        wait_for_count(|| gate.pending_count(), 1, "overflow root queued").await;
        assert!(gate.respond(gate.pending_queue()[0].id, false));
        assert!(!await_within(&mut h, "overflow root").await);
        assert_eq!(gate.remaining_session_allowance(), 0);
    }

    #[tokio::test]
    async fn session_allowance_permits_safe_prefix_and_blocks_chained_commands() {
        assert_eq!(safe_shell_session_prefix("cargo test -p gestu-llm"), Some("cargo test".into()));
        assert_eq!(safe_shell_session_prefix("pytest tests/"), Some("pytest".into()));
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
                "cargo test -p gestu-tools",
                vec![("Command".into(), "cargo test -p gestu-tools".into())],
                "",
                None,
            )
            .await
        });
        wait_for_count(|| gate.pending_count(), 1, "shell queued").await;
        assert!(gate.respond_allow_session(gate.pending_queue()[0].id));
        assert!(await_within(&mut h, "session-approved").await);

        // Subsequent `cargo test ...` auto-approves immediately with zero prompt.
        assert!(
            gate.confirm_action(
                DestructiveActionType::ShellCommand,
                "Execute PowerShell command",
                "cargo test --workspace",
                vec![("Command".into(), "cargo test --workspace".into())],
                "",
                None,
            )
            .await
        );
        // Chained command does NOT inherit session allowance and times out denied.
        assert!(
            !gate
                .confirm_action(
                    DestructiveActionType::ShellCommand,
                    "Execute PowerShell command",
                    "cargo test; whoami",
                    vec![("Command".into(), "cargo test; whoami".into())],
                    "",
                    None,
                )
                .await
        );
    }
}
