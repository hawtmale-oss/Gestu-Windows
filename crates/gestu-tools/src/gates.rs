use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use gestu_storage::settings::AppSettings;
use tokio::sync::{Mutex, oneshot, watch};

pub const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_secs(120);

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

struct PendingSlot<R, A> {
    request: R,
    tx: oneshot::Sender<A>,
}

struct ClearOnDrop<R, A> {
    id: u64,
    pending: Arc<std::sync::Mutex<Option<PendingSlot<R, A>>>>,
    notify: Arc<watch::Sender<u64>>,
    id_of: fn(&R) -> u64,
}

impl<R, A> Drop for ClearOnDrop<R, A> {
    fn drop(&mut self) {
        let mut guard = self.pending.lock().expect("gate pending mutex poisoned");
        if guard.as_ref().is_some_and(|s| (self.id_of)(&s.request) == self.id) {
            *guard = None;
            let next = self.notify.borrow().wrapping_add(1);
            let _ = self.notify.send(next);
        }
    }
}

/// Gate 1: Interactive confirmation banner for destructive/host/external actions.
/// Fixes Kotlin leak patterns using RAII `ClearOnDrop` so cancelled/timed-out callers always clear pending state.
pub struct ActionConfirmationGate {
    settings: AppSettings,
    turn_lock: Mutex<()>,
    next_id: AtomicU64,
    pending: Arc<std::sync::Mutex<Option<PendingSlot<DestructiveActionRequest, bool>>>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
    wakeup: Option<ApprovalWakeupFn>,
}

impl ActionConfirmationGate {
    pub fn new(settings: AppSettings, wakeup: Option<ApprovalWakeupFn>) -> Self {
        let (tx, rx) = watch::channel(0u64);
        Self {
            settings,
            turn_lock: Mutex::new(()),
            next_id: AtomicU64::new(1),
            pending: Arc::new(std::sync::Mutex::new(None)),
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

    pub fn is_confirmation_required(&self, action_type: DestructiveActionType) -> bool {
        if self.settings.is_full_access_mode() {
            return false;
        }
        action_type.is_mandatory() || self.settings.confirm_destructive_actions()
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn current_pending(&self) -> Option<DestructiveActionRequest> {
        self.pending
            .lock()
            .expect("pending lock poisoned")
            .as_ref()
            .map(|s| s.request.clone())
    }

    pub fn respond(&self, request_id: u64, allow: bool) -> bool {
        let slot = {
            let mut guard = self.pending.lock().expect("pending lock poisoned");
            if guard.as_ref().is_some_and(|s| s.request.id == request_id) {
                guard.take()
            } else {
                None
            }
        };
        if let Some(s) = slot {
            let next = self.notify_tx.borrow().wrapping_add(1);
            let _ = self.notify_tx.send(next);
            let _ = s.tx.send(allow);
            true
        } else {
            false
        }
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
        let _turn = self.turn_lock.lock().await;
        if !self.is_confirmation_required(action_type) {
            return true;
        }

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
        {
            let mut guard = self.pending.lock().expect("pending lock poisoned");
            *guard = Some(PendingSlot { request: req, tx });
        }
        let next = self.notify_tx.borrow().wrapping_add(1);
        let _ = self.notify_tx.send(next);

        if let Some(cb) = &self.wakeup {
            cb(&summary);
        }

        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &DestructiveActionRequest| r.id,
        };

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
    turn_lock: Mutex<()>,
    next_id: AtomicU64,
    remaining_session: AtomicI64,
    pending: Arc<std::sync::Mutex<Option<PendingSlot<RootAccessRequest, bool>>>>,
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
            turn_lock: Mutex::new(()),
            next_id: AtomicU64::new(1),
            remaining_session: AtomicI64::new(0),
            pending: Arc::new(std::sync::Mutex::new(None)),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
            wakeup,
        }
    }

    pub fn current_pending(&self) -> Option<RootAccessRequest> {
        self.pending
            .lock()
            .expect("root pending lock poisoned")
            .as_ref()
            .map(|s| s.request.clone())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn respond(&self, request_id: u64, allow: bool) -> bool {
        let slot = {
            let mut guard = self.pending.lock().expect("root pending lock poisoned");
            if guard.as_ref().is_some_and(|s| s.request.id == request_id) {
                guard.take()
            } else {
                None
            }
        };
        if let Some(s) = slot {
            if allow {
                self.remaining_session.store(3, Ordering::SeqCst);
            }
            let next = self.notify_tx.borrow().wrapping_add(1);
            let _ = self.notify_tx.send(next);
            let _ = s.tx.send(allow);
            true
        } else {
            false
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
        if self.settings.is_full_access_mode() {
            return true;
        }
        let rem = self.remaining_session.load(Ordering::SeqCst);
        if rem > 0 {
            self.remaining_session.fetch_sub(1, Ordering::SeqCst);
            return true;
        }

        let _turn = self.turn_lock.lock().await;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = RootAccessRequest {
            id,
            command: command.to_string(),
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().expect("root pending lock poisoned");
            *guard = Some(PendingSlot { request: req, tx });
        }
        let next = self.notify_tx.borrow().wrapping_add(1);
        let _ = self.notify_tx.send(next);
        if let Some(cb) = &self.wakeup {
            cb("Administrator/Root command approval needed");
        }
        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &RootAccessRequest| r.id,
        };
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
    pending: Arc<std::sync::Mutex<Option<PendingSlot<MemoryConsentRequest, MemoryConsentOutcome>>>>,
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
            pending: Arc::new(std::sync::Mutex::new(None)),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn current_pending(&self) -> Option<MemoryConsentRequest> {
        self.pending
            .lock()
            .expect("mem lock poisoned")
            .as_ref()
            .map(|s| s.request.clone())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn respond(&self, id: u64, outcome: MemoryConsentOutcome) -> bool {
        let slot = {
            let mut guard = self.pending.lock().expect("mem lock poisoned");
            if guard.as_ref().is_some_and(|s| s.request.id == id) {
                guard.take()
            } else {
                None
            }
        };
        if let Some(s) = slot {
            let next = self.notify_tx.borrow().wrapping_add(1);
            let _ = self.notify_tx.send(next);
            let _ = s.tx.send(outcome);
            true
        } else {
            false
        }
    }

    pub async fn request(&self, key: &str, content: &str, is_forget: bool) -> MemoryConsentOutcome {
        if !self.settings.is_memory_enabled() {
            return MemoryConsentOutcome::Dismiss;
        }
        if self.settings.is_full_access_mode() {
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
        {
            let mut guard = self.pending.lock().expect("mem lock poisoned");
            *guard = Some(PendingSlot { request: req, tx });
        }
        let next = self.notify_tx.borrow().wrapping_add(1);
        let _ = self.notify_tx.send(next);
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanApprovalDecision {
    ApproveOnce,
    ApproveWorkspaceForTurn,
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
    pending: Arc<std::sync::Mutex<Option<PendingSlot<PlanApprovalRequest, PlanApprovalDecision>>>>,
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
            pending: Arc::new(std::sync::Mutex::new(None)),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn current_pending(&self) -> Option<PlanApprovalRequest> {
        self.pending
            .lock()
            .expect("plan lock poisoned")
            .as_ref()
            .map(|s| s.request.clone())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn respond(&self, id: u64, decision: PlanApprovalDecision) -> bool {
        let slot = {
            let mut guard = self.pending.lock().expect("plan lock poisoned");
            if guard.as_ref().is_some_and(|s| s.request.id == id) {
                guard.take()
            } else {
                None
            }
        };
        if let Some(s) = slot {
            let next = self.notify_tx.borrow().wrapping_add(1);
            let _ = self.notify_tx.send(next);
            let _ = s.tx.send(decision);
            true
        } else {
            false
        }
    }

    pub async fn request_plan(&self, title: &str, steps: Vec<String>) -> PlanApprovalDecision {
        if steps.is_empty() || self.settings.is_full_access_mode() {
            return PlanApprovalDecision::ApproveOnce;
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = PlanApprovalRequest {
            id,
            title: title.to_string(),
            steps,
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().expect("plan lock poisoned");
            *guard = Some(PendingSlot { request: req, tx });
        }
        let next = self.notify_tx.borrow().wrapping_add(1);
        let _ = self.notify_tx.send(next);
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
    turn_lock: Mutex<()>,
    next_id: AtomicU64,
    pending: Arc<std::sync::Mutex<Option<PendingSlot<SoulPromotionRequest, bool>>>>,
    notify_tx: Arc<watch::Sender<u64>>,
    notify_rx: watch::Receiver<u64>,
    timeout: Duration,
}

impl SoulPromotionGate {
    pub fn new(settings: AppSettings) -> Self {
        let (tx, rx) = watch::channel(0u64);
        Self {
            settings,
            turn_lock: Mutex::new(()),
            next_id: AtomicU64::new(1),
            pending: Arc::new(std::sync::Mutex::new(None)),
            notify_tx: Arc::new(tx),
            notify_rx: rx,
            timeout: DEFAULT_GATE_TIMEOUT,
        }
    }

    pub fn current_pending(&self) -> Option<SoulPromotionRequest> {
        self.pending
            .lock()
            .expect("soul lock poisoned")
            .as_ref()
            .map(|s| s.request.clone())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.notify_rx.clone()
    }

    pub fn respond(&self, id: u64, allow: bool) -> bool {
        let slot = {
            let mut guard = self.pending.lock().expect("soul lock poisoned");
            if guard.as_ref().is_some_and(|s| s.request.id == id) {
                guard.take()
            } else {
                None
            }
        };
        if let Some(s) = slot {
            let next = self.notify_tx.borrow().wrapping_add(1);
            let _ = self.notify_tx.send(next);
            let _ = s.tx.send(allow);
            true
        } else {
            false
        }
    }

    pub async fn request_promotion(&self, addition: &str, reason: &str) -> bool {
        if self.settings.is_full_access_mode() {
            return true;
        }
        let _turn = self.turn_lock.lock().await;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = SoulPromotionRequest {
            id,
            addition: addition.to_string(),
            reason: reason.to_string(),
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().expect("soul lock poisoned");
            *guard = Some(PendingSlot { request: req, tx });
        }
        let next = self.notify_tx.borrow().wrapping_add(1);
        let _ = self.notify_tx.send(next);
        let _guard = ClearOnDrop {
            id,
            pending: self.pending.clone(),
            notify: self.notify_tx.clone(),
            id_of: |r: &SoulPromotionRequest| r.id,
        };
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
            action: Arc::new(ActionConfirmationGate::new(settings.clone(), wakeup.clone())),
            root: Arc::new(RootAccessGate::new(settings.clone(), wakeup)),
            memory: Arc::new(MemoryConsentGate::new(settings.clone())),
            plan: Arc::new(PlanApprovalGate::new(settings.clone())),
            soul: Arc::new(SoulPromotionGate::new(settings)),
        }
    }
}
