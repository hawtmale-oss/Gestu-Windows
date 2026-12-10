//! Per-conversation turn runtime (S1b extraction from `state.rs`).
//!
//! Previously every turn fought over singleton slots on `AppController`
//! (`is_streaming`, `stream_text`/`stream_reasoning`/`stream_status`,
//! `turn_cancel_tx`, `steering_queue`, `stream_started_at`,
//! `pending_steering_count`), so two conversations could never stream
//! concurrently even though `ChatTurnEngine` itself is stateless. Each
//! conversation now owns a [`TurnRuntime`] held in a registry on the
//! controller; the four `is_streaming.swap(true)` entry guards
//! (send/edit/regenerate/retry), cancel/stop, the steering queue and the
//! TurnEvent forwarding all operate on the originating conversation's
//! runtime.
//!
//! Compatibility shims: `ui/chat.rs`, `ui/shell.rs`, `voice.rs` and
//! `model_picker.rs` read `AppController.is_streaming`,
//! `.stream_text`, `.stream_reasoning`, `.stream_status` and
//! `.pending_steering_count` as plain fields. Those fields are now the
//! `Active*` proxy types below, which delegate to the *active*
//! conversation's runtime, so those files compile and behave unchanged
//! for the single-turn UI path. The proxies are read/load-oriented
//! snapshots (see [`ActiveStringSlot::write`] for the write shim); new
//! code should use [`TurnRuntime`] directly via
//! `AppController::runtime_for` / `AppController::active_runtime`.
//!
//! Residual singleton coupling (documented, owned by S3 UI work):
//! `chat_messages` is still the single visible conversation's message
//! list — event forwarding appends to it only when the turn's
//! conversation is the active one (originating indices for DB upserts
//! are tracked per-turn regardless). Provider/service selection and
//! other `AppSettings` remain global.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

use gestu_llm::engine::SteeringQueue;
use tokio::sync::watch;

/// Poison-recovering lock helpers. Use these instead of expecting on
/// lock poisoning so a panicking holder can never wedge (or crash)
/// every later caller on the same lock: poisoning is the only failure
/// mode of `lock()`/`read()`/`write()`, and the recovered guard is the
/// same value a successful lock would return. (If the holder panicked
/// mid-mutation its data may be inconsistent either way — wedging
/// every later lock into a cascading panic is strictly worse.)
pub(crate) fn lock_recover<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn read_recover<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn write_recover<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Registry mapping conversation id -> that conversation's turn runtime.
pub type TurnRuntimeRegistry = RwLock<HashMap<String, Arc<TurnRuntime>>>;

/// Get the runtime for `conversation_id`, creating it on first use.
/// The same id always yields the same `Arc` (stable identity is what
/// lets stream callbacks capture their runtime up front).
pub fn runtime_for(
    registry: &TurnRuntimeRegistry,
    conversation_id: &str,
) -> Arc<TurnRuntime> {
    if let Some(existing) = read_recover(registry).get(conversation_id) {
        return Arc::clone(existing);
    }
    let mut map = write_recover(registry);
    Arc::clone(
        map.entry(conversation_id.to_owned())
            .or_insert_with(|| Arc::new(TurnRuntime::new(conversation_id))),
    )
}

/// All mutable state belonging to one conversation's in-flight turn.
/// Field types/semantics mirror the former `AppController` singletons
/// exactly (`AtomicBool` guard, `RwLock<String>` stream buffers,
/// `watch::Sender<bool>` cancel slot, engine `SteeringQueue`).
pub struct TurnRuntime {
    pub is_streaming: AtomicBool,
    pub stream_text: RwLock<String>,
    pub stream_reasoning: RwLock<String>,
    pub stream_status: RwLock<String>,
    pub stream_started_at: Mutex<Option<Instant>>,
    pub pending_steering_count: AtomicUsize,
    pub steering_queue: Arc<SteeringQueue>,
    cancel_tx: Mutex<Option<watch::Sender<bool>>>,
}

impl TurnRuntime {
    pub fn new(_conversation_id: &str) -> Self {
        Self {
            is_streaming: AtomicBool::new(false),
            stream_text: RwLock::new(String::new()),
            stream_reasoning: RwLock::new(String::new()),
            stream_status: RwLock::new(String::new()),
            stream_started_at: Mutex::new(None),
            pending_steering_count: AtomicUsize::new(0),
            steering_queue: Arc::new(SteeringQueue::new()),
            cancel_tx: Mutex::new(None),
        }
    }

    /// Claim the streaming slot. Returns `true` if a turn was already
    /// streaming on THIS runtime (the former `swap(true)` guard).
    pub fn begin(&self) -> bool {
        self.is_streaming.swap(true, Ordering::SeqCst)
    }

    /// Release the streaming slot (counts as the former
    /// `is_streaming.store(false, ..)` on early-exit paths).
    pub fn end(&self) {
        self.is_streaming.store(false, Ordering::SeqCst);
    }

    pub fn is_active(&self) -> bool {
        self.is_streaming.load(Ordering::SeqCst)
    }

    /// S9b: queued steering messages, oldest first (composer chips).
    pub fn queued_steering(&self) -> Vec<String> {
        self.steering_queue.snapshot()
    }

    /// S9b: remove one queued steering message; keeps the legacy
    /// pending counter in step best-effort (engine drain is truth).
    pub fn remove_queued_steering(&self, index: usize) -> Option<String> {
        let removed = self.steering_queue.remove_at(index)?;
        self.pending_steering_count
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| Some(n.saturating_sub(1)))
            .ok();
        Some(removed)
    }

    /// Install this turn's cancel sender, replacing any stale one
    /// (mirrors `*turn_cancel_tx.lock() = Some(cancel_tx)`).
    pub fn set_cancel(&self, tx: watch::Sender<bool>) {
        *lock_recover(&self.cancel_tx) = Some(tx);
    }

    /// Fire this runtime's cancel signal only. Returns `true` if a
    /// sender was present. Mirrors `stop_streaming`'s take+send.
    pub fn cancel(&self) -> bool {
        match lock_recover(&self.cancel_tx).take() {
            Some(tx) => {
                let _ = tx.send(true);
                true
            }
            None => false,
        }
    }

    /// Pre-turn reset formerly inlined in `spawn_turn_from_history`:
    /// clear stream buffers, mark `Thinking...`, stamp start time,
    /// drop queued steering and reset its counter.
    pub fn reset_for_turn(&self) {
        *write_recover(&self.stream_text) = String::new();
        *write_recover(&self.stream_reasoning) = String::new();
        *write_recover(&self.stream_status) = "Thinking...".into();
        *lock_recover(&self.stream_started_at) = Some(Instant::now());
        self.steering_queue.clear();
        self.pending_steering_count.store(0, Ordering::SeqCst);
    }

    /// Post-turn teardown formerly inlined at the end of
    /// `spawn_turn_from_history`.
    pub fn finish_turn(&self) {
        self.is_streaming.store(false, Ordering::SeqCst);
        *lock_recover(&self.stream_started_at) = None;
        self.steering_queue.clear();
        self.pending_steering_count.store(0, Ordering::SeqCst);
        *write_recover(&self.stream_status) = String::new();
    }

    pub fn append_text(&self, delta: &str) {
        write_recover(&self.stream_text).push_str(delta);
    }

    pub fn append_reasoning(&self, delta: &str) {
        write_recover(&self.stream_reasoning).push_str(delta);
    }

    pub fn set_status(&self, status: impl Into<String>) {
        *write_recover(&self.stream_status) = status.into();
    }

    /// `TurnEvent::MessageAppended` clears whatever streamed text /
    /// reasoning preceded the persisted message.
    pub fn clear_stream_deltas(&self) {
        *write_recover(&self.stream_text) = String::new();
        *write_recover(&self.stream_reasoning) = String::new();
    }

    /// Combined buffered length, for the forwarder's adaptive refresh
    /// cadence.
    pub fn stream_deltas_len(&self) -> usize {
        read_recover(&self.stream_text).len() + read_recover(&self.stream_reasoning).len()
    }

    pub fn stream_elapsed_secs(&self) -> Option<f32> {
        lock_recover(&self.stream_started_at)
            .map(|started| started.elapsed().as_secs_f32())
    }
}

/// Shared handle resolving "the active conversation's runtime" from a
/// registry plus the controller's current-conversation-id cell. Every
/// legacy-field proxy holds one clone of this.
#[derive(Clone)]
pub struct ActiveRuntimeRef {
    registry: Arc<TurnRuntimeRegistry>,
    current_conversation_id: Arc<RwLock<String>>,
}

impl ActiveRuntimeRef {
    pub fn new(
        registry: Arc<TurnRuntimeRegistry>,
        current_conversation_id: Arc<RwLock<String>>,
    ) -> Self {
        Self {
            registry,
            current_conversation_id,
        }
    }

    pub fn active_conversation_id(&self) -> String {
        read_recover(&self.current_conversation_id).clone()
    }

    pub fn resolve(&self) -> Arc<TurnRuntime> {
        let id = self.active_conversation_id();
        runtime_for(&self.registry, &id)
    }
}

/// Shim for the former `pub is_streaming: AtomicBool` field. Supports
/// the `load`/`store`/`swap` surface existing callers use, delegated
/// to the active conversation's runtime.
#[derive(Clone)]
pub struct ActiveStreamingFlag {
    active: ActiveRuntimeRef,
}

impl ActiveStreamingFlag {
    pub fn new(active: ActiveRuntimeRef) -> Self {
        Self { active }
    }

    pub fn load(&self, ordering: Ordering) -> bool {
        self.active.resolve().is_streaming.load(ordering)
    }

    pub fn store(&self, value: bool, ordering: Ordering) {
        self.active.resolve().is_streaming.store(value, ordering);
    }

    pub fn swap(&self, value: bool, ordering: Ordering) -> bool {
        self.active.resolve().is_streaming.swap(value, ordering)
    }
}

/// Shim for the former `pub pending_steering_count: AtomicUsize` field
/// (UI reads `load` only; full atomic surface provided anyway).
#[derive(Clone)]
pub struct ActiveAtomicUsize {
    active: ActiveRuntimeRef,
}

impl ActiveAtomicUsize {
    pub fn new(active: ActiveRuntimeRef) -> Self {
        Self { active }
    }

    pub fn load(&self, ordering: Ordering) -> usize {
        self.active
            .resolve()
            .pending_steering_count
            .load(ordering)
    }

    pub fn store(&self, value: usize, ordering: Ordering) {
        self.active
            .resolve()
            .pending_steering_count
            .store(value, ordering);
    }

    pub fn fetch_add(&self, value: usize, ordering: Ordering) -> usize {
        self.active
            .resolve()
            .pending_steering_count
            .fetch_add(value, ordering)
    }

    pub fn fetch_sub(&self, value: usize, ordering: Ordering) -> usize {
        self.active
            .resolve()
            .pending_steering_count
            .fetch_sub(value, ordering)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamSlot {
    Text,
    Reasoning,
    Status,
}

impl StreamSlot {
    fn lock<'a>(&self, runtime: &'a TurnRuntime) -> &'a RwLock<String> {
        match self {
            Self::Text => &runtime.stream_text,
            Self::Reasoning => &runtime.stream_reasoning,
            Self::Status => &runtime.stream_status,
        }
    }
}

/// Owned snapshot returned by [`ActiveStringSlot::read`]. Derefs to
/// `String` (so `.len()`, `.is_empty()`, string formatting all work)
/// and is deliberately NOT `Clone`: existing callers clone the
/// snapshot, which must resolve through the deref to `String::clone`
/// and yield a `String`, not a snapshot copy.
pub struct ActiveStringSnapshot(String);

impl Deref for ActiveStringSnapshot {
    type Target = String;

    fn deref(&self) -> &String {
        &self.0
    }
}

impl DerefMut for ActiveStringSnapshot {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.0
    }
}

/// Write-back guard returned by [`ActiveStringSlot::write`]. Holds a
/// snapshot taken at `write()` time and writes it back to the active
/// runtime's slot on drop, so assignment through the guard and
/// `push_str` on it keep working. This is a
/// compatibility shim only — two live write guards do not see each
/// other's edits; new code writes the `TurnRuntime` fields directly.
pub struct ActiveStringWriteGuard {
    runtime: Arc<TurnRuntime>,
    slot: StreamSlot,
    buffer: String,
}

impl Deref for ActiveStringWriteGuard {
    type Target = String;

    fn deref(&self) -> &String {
        &self.buffer
    }
}

impl DerefMut for ActiveStringWriteGuard {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.buffer
    }
}

impl Drop for ActiveStringWriteGuard {
    fn drop(&mut self) {
        let mut guard = write_recover(self.slot.lock(&self.runtime));
        *guard = std::mem::take(&mut self.buffer);
    }
}

/// Shim for the former `pub stream_text/stream_reasoning/stream_status:
/// RwLock<String>` fields (UI and debug endpoints read them). `read()`
/// and `write()` return snapshot `Result`s (always `Ok` — poison is
/// recovered internally instead of surfaced); prefer the inherent
/// `read_recover()` below for reads, which hands back the snapshot
/// directly and can never panic.
#[derive(Clone)]
pub struct ActiveStringSlot {
    active: ActiveRuntimeRef,
    slot: StreamSlot,
}

impl ActiveStringSlot {
    pub fn new(active: ActiveRuntimeRef, slot: StreamSlot) -> Self {
        Self { active, slot }
    }

    pub fn text(active: ActiveRuntimeRef) -> Self {
        Self::new(active, StreamSlot::Text)
    }

    pub fn reasoning(active: ActiveRuntimeRef) -> Self {
        Self::new(active, StreamSlot::Reasoning)
    }

    pub fn status(active: ActiveRuntimeRef) -> Self {
        Self::new(active, StreamSlot::Status)
    }

    pub fn read(&self) -> Result<ActiveStringSnapshot, String> {
        let runtime = self.active.resolve();
        Ok(ActiveStringSnapshot(
            read_recover(self.slot.lock(&runtime)).clone(),
        ))
    }

    pub fn write(&self) -> Result<ActiveStringWriteGuard, String> {
        let runtime = self.active.resolve();
        let buffer = read_recover(self.slot.lock(&runtime)).clone();
        Ok(ActiveStringWriteGuard {
            runtime,
            slot: self.slot,
            buffer,
        })
    }

    /// Panic-free snapshot: `read()` is always `Ok` (poison is
    /// recovered internally), so the `Err` fallback is unreachable in
    /// practice and yields an empty snapshot rather than panicking.
    pub fn read_recover(&self) -> ActiveStringSnapshot {
        self.read()
            .unwrap_or_else(|_| ActiveStringSnapshot(String::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry_with_ab() -> (Arc<TurnRuntimeRegistry>, Arc<TurnRuntime>, Arc<TurnRuntime>) {
        let registry: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));
        let a = runtime_for(&registry, "conv-a");
        let b = runtime_for(&registry, "conv-b");
        (registry, a, b)
    }

    #[test]
    fn f2a_two_runtimes_are_fully_independent() {
        let (_registry, a, b) = registry_with_ab();

        // Streaming claim is per-runtime.
        assert!(!a.begin(), "first begin on A claims the slot");
        assert!(a.begin(), "second begin on A sees A already streaming");
        assert!(!b.is_active(), "B must be unaffected by A's guard");
        assert!(!b.begin(), "B can claim its own slot while A streams");

        // Stream buffers, status, started-at are per-runtime.
        a.append_text("hello ");
        a.append_text("from A");
        a.append_reasoning("thinking A");
        a.set_status("Running tool...");
        *lock_recover(&a.stream_started_at) = Some(Instant::now());
        assert_eq!(*read_recover(&a.stream_text), "hello from A");
        assert_eq!(*read_recover(&a.stream_reasoning), "thinking A");
        assert_eq!(*read_recover(&b.stream_text), "");
        assert_eq!(*read_recover(&b.stream_reasoning), "");
        assert_eq!(*read_recover(&b.stream_status), "");
        assert!(b.stream_elapsed_secs().is_none());

        // Steering queue + counter are per-runtime.
        a.steering_queue.enqueue("steer A only");
        let count_a = a.pending_steering_count.fetch_add(1, Ordering::SeqCst) + 1;
        assert_eq!(count_a, 1);
        assert!(a.steering_queue.has_pending());
        assert!(!b.steering_queue.has_pending(), "B queue must stay empty");
        assert_eq!(b.pending_steering_count.load(Ordering::SeqCst), 0);
        assert_eq!(a.steering_queue.drain(), vec!["steer A only".to_string()]);
        assert!(!a.steering_queue.has_pending());

        // Cancel is per-runtime: firing A must not cancel B.
        let (tx_a, rx_a) = watch::channel(false);
        let (tx_b, rx_b) = watch::channel(false);
        a.set_cancel(tx_a);
        b.set_cancel(tx_b);
        assert!(a.cancel());
        assert!(*rx_a.borrow(), "A's receiver must observe cancel");
        assert!(!*rx_b.borrow(), "B must NOT observe A's cancel");
        assert!(b.is_active(), "B still streaming after A cancelled");
        assert!(!a.cancel(), "A's sender was consumed by the first cancel");

        // Ending A does not end B; reset/finish are scoped too.
        a.end();
        assert!(!a.is_active());
        assert!(b.is_active());
        b.reset_for_turn();
        assert_eq!(*read_recover(&b.stream_status), "Thinking...");
        assert_eq!(
            *read_recover(&a.stream_status),
            "Running tool...",
            "B's reset must not touch A's slots"
        );
        b.finish_turn();
        assert!(!b.is_active());
        assert!(b.stream_elapsed_secs().is_none());
    }

    #[test]
    fn f2b_runtime_for_same_id_same_arc_different_ids_differ() {
        let registry: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));

        let a1 = runtime_for(&registry, "conv-a");
        a1.append_text("persisted across lookups");
        let a2 = runtime_for(&registry, "conv-a");
        assert!(Arc::ptr_eq(&a1, &a2), "same id must return the same Arc");
        assert_eq!(
            *read_recover(&a2.stream_text),
            "persisted across lookups",
            "re-lookup must not reset runtime state"
        );

        let b = runtime_for(&registry, "conv-b");
        assert!(!Arc::ptr_eq(&a1, &b), "different ids must differ");
        assert_eq!(read_recover(&registry).len(), 2);

        // Empty id is just another key (e.g. legacy/global chat).
        let anon = runtime_for(&registry, "");
        assert!(!Arc::ptr_eq(&anon, &a1));
        assert!(Arc::ptr_eq(&anon, &runtime_for(&registry, "")));
    }

    /// F2c stand-in at runtime-isolation level: two concurrent "turn"
    /// tasks claiming their own runtimes, appending deltas and
    /// honouring only their own cancel. A true controller-level test
    /// would need a constructible `AppController` + mock engine;
    /// `AppController::initialize` performs single-instance/DPAPI/DB/
    /// tray setup against the real data dir and `ChatTurnEngine` is a
    /// concrete HTTP client (its loopback mock server in gestu-llm
    /// tests drives the engine alone), so no such seam exists here.
    #[test]
    fn f2c_concurrent_turn_tasks_isolate_streams_and_cancel() {
        let registry: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        runtime.block_on(async {
            let a = runtime_for(&registry, "conv-a");
            let b = runtime_for(&registry, "conv-b");

            let (cancel_tx_a, mut cancel_rx_a) = watch::channel(false);
            let (cancel_tx_b, cancel_rx_b) = watch::channel(false);
            a.set_cancel(cancel_tx_a);
            b.set_cancel(cancel_tx_b);

            let task_a = {
                let a = Arc::clone(&a);
                tokio::spawn(async move {
                    assert!(!a.begin());
                    a.append_text("a1");
                    // Park until cancelled, then stop appending.
                    let _ = cancel_rx_a.changed().await;
                    a.append_text("a-after-cancel");
                    a.end();
                })
            };
            let task_b = {
                let b = Arc::clone(&b);
                let cancel_rx_b = cancel_rx_b.clone();
                tokio::spawn(async move {
                    assert!(!b.begin(), "B claims its slot while A streams");
                    b.append_text("b1");
                    // Yield so A's cancel lands while B is mid-turn.
                    tokio::task::yield_now().await;
                    assert!(
                        !*cancel_rx_b.borrow(),
                        "B must not observe A's cancel"
                    );
                    b.append_text("b2");
                    b.end();
                })
            };

            // Give both tasks a chance to claim + append before cancelling A.
            tokio::task::yield_now().await;
            assert!(a.cancel(), "cancelling A only");
            task_a.await.expect("task A");
            task_b.await.expect("task B");

            assert_eq!(*read_recover(&a.stream_text), "a1a-after-cancel");
            assert_eq!(
                *read_recover(&b.stream_text),
                "b1b2",
                "B's stream continued past A's cancel, unaffected"
            );
            assert!(!*cancel_rx_b.borrow());
            assert!(!a.is_active() && !b.is_active());
        });
    }

    #[test]
    fn active_proxies_delegate_to_active_runtime_and_follow_switch() {
        let registry: Arc<TurnRuntimeRegistry> = Arc::new(RwLock::new(HashMap::new()));
        let current = Arc::new(RwLock::new("conv-a".to_string()));
        let active = ActiveRuntimeRef::new(Arc::clone(&registry), Arc::clone(&current));

        let streaming = ActiveStreamingFlag::new(active.clone());
        let text = ActiveStringSlot::text(active.clone());
        let status = ActiveStringSlot::status(active.clone());
        let pending = ActiveAtomicUsize::new(active);

        // Initially A: empty slots, not streaming.
        assert!(!streaming.load(Ordering::SeqCst));
        let snapshot_text: String = text.read().expect("st").clone();
        assert_eq!(snapshot_text, "");
        assert_eq!(text.read().expect("st").len(), 0);

        // Write-back shim: assignment through the write guard lands in A.
        *text.write().expect("st") = "hello A".into();
        *status.write().expect("ss") = "Thinking...".into();
        let a = runtime_for(&registry, "conv-a");
        assert!(!a.begin());
        let count = pending.fetch_add(1, Ordering::SeqCst) + 1;
        assert_eq!(count, 1);
        assert_eq!(a.pending_steering_count.load(Ordering::SeqCst), 1);

        assert!(streaming.load(Ordering::SeqCst));
        let snapshot_text: String = text.read().expect("st").clone();
        assert_eq!(snapshot_text, "hello A");
        assert_eq!(status.read().expect("ss").clone(), "Thinking...");

        // Switch active conversation to B: proxies now resolve to B.
        *write_recover(&current) = "conv-b".into();
        assert!(!streaming.load(Ordering::SeqCst), "B is not streaming");
        let b_text: String = text.read().expect("st").clone();
        assert_eq!(b_text, "", "B's text slot starts empty");
        assert_eq!(pending.load(Ordering::SeqCst), 0);

        // Writes while B is active land in B only.
        text.write().expect("st").push_str("hello B");
        let b = runtime_for(&registry, "conv-b");
        assert_eq!(*read_recover(&b.stream_text), "hello B");
        assert_eq!(*read_recover(&a.stream_text), "hello A");

        // Switching back restores A's view (its turn may still be live).
        *write_recover(&current) = "conv-a".into();
        assert!(streaming.load(Ordering::SeqCst));
        let back_text: String = text.read().expect("st").clone();
        assert_eq!(back_text, "hello A");
    }
}
