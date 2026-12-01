use std::collections::{HashMap, HashSet};
use std::hash::{Hash as _, Hasher as _};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use chrono::Utc;
use gestu_crypto::{DpapiSettings, SettingsStore, get_or_create_db_key};
use gestu_llm::catalog::{RemoteModelInfo, ServiceDef, all_services, fetch_models, service_by_id};
use gestu_llm::engine::{ChatTurnEngine, ProviderCandidate, TurnEvent, TurnParams};
use gestu_llm::pro::{ProKeyProvisioner, ProManager};
use gestu_llm::prompt::{
    ChatPromptRuntimeContext, ChatSystemPromptParams, SystemPromptVariant, build_chat_system_prompt,
};
use gestu_llm::stream::ServiceCredentials;
use gestu_storage::models::{
    Attachment, ChatMessage, ChatRole, Conversation, MemoryCategory,
    McpServerConfig, MessagePart, ServiceInstance, SharedFolderConfig, ThemeMode,
};
use gestu_storage::settings::AppSettings;
use gestu_storage::{
    CommitmentStore, ConversationStore, HeartbeatStore, MemoryStore, RunLedgerStore, TaskStore,
    TrustLedgerStore,
};
use gestu_tools::all_builtin_tools;
use gestu_tools::gates::ConsentGates;
use gestu_tools::mcp::manager::{McpServerManager, McpServerStatus};
use gestu_tools::mcp::presets::{PopularMcpServer, import_claude_desktop_config, popular_mcp_servers};
use gestu_tools::powershell::default_documents_gestu_workspace;
use gestu_tools::registry::{ToolContext, ToolRegistry};
use gestu_win::debug_server::{DebugBridge, DesktopDebugServer};
use gestu_win::host::{WindowGeometry, WindowsHost};
use gestu_win::hotkey::GlobalHotkey;
use gestu_win::job_object::WindowsJobObject;
use gestu_win::registry::{is_start_with_windows, set_start_with_windows};
use gestu_win::scheduler::{SchedulerDeps, spawn_scheduler};
use gestu_win::single_instance::{SingleInstanceGuard, SingleInstanceOutcome, acquire_or_activate};
use gestu_win::tray::{SystemTrayController, TrayAction, show_windows_toast};
use image::codecs::jpeg::JpegEncoder;
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::theme::{GestuPalette, palette_for};
use crate::ui::dynamic_ui::DynamicUiStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRoute {
    Chat,
    Activity,
    Settings,
}

impl AppRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Activity => "activity",
            Self::Settings => "settings",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chat" => Some(Self::Chat),
            "activity" => Some(Self::Activity),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    Providers,
    ProLicence,
    SoulMemory,
    ToolsPermissions,
    McpServers,
    Automation,
    AppearanceData,
}

impl SettingsSection {
    pub const ALL: &'static [(Self, &'static str)] = &[
        (Self::Providers, "Providers & Models"),
        (Self::ProLicence, "Gestu Pro & Licence"),
        (Self::SoulMemory, "Soul & Memory"),
        (Self::ToolsPermissions, "Tools & Permissions"),
        (Self::McpServers, "MCP Servers"),
        (Self::Automation, "Automation & Heartbeat"),
        (Self::AppearanceData, "Appearance & Data"),
    ];
}

#[derive(Debug, Clone)]
pub enum UiNotification {
    Refresh,
    Navigate(AppRoute),
    ThemeChanged,
    WindowActivate,
    NewChat,
    Quit,
    StatusMessage(String),
}

pub const GEOMETRY_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);
pub const STREAM_REFRESH_INTERVAL: Duration = Duration::from_millis(25);
pub const UNDO_DELETE_DURATION: Duration = Duration::from_secs(6);

#[derive(Debug, Clone)]
struct VersionSlot {
    versions: Vec<ChatMessage>,
    active: usize,
}

/// In-memory assistant message version store keyed by `(conversation_id, message_index)`.
#[derive(Debug, Default)]
pub struct MessageVersionStore {
    slots: HashMap<(String, usize), VersionSlot>,
}

impl MessageVersionStore {
    /// Ensure the original message at `index` is recorded as version 0 before regenerating.
    pub fn record_existing(&mut self, conv_id: &str, index: usize, msg: ChatMessage) {
        let entry = self
            .slots
            .entry((conv_id.to_string(), index))
            .or_insert_with(|| VersionSlot {
                versions: vec![msg.clone()],
                active: 0,
            });
        if entry.versions.is_empty() {
            entry.versions.push(msg);
            entry.active = 0;
        }
    }

    /// Append a newly generated assistant response and make it active.
    pub fn push_new_version(&mut self, conv_id: &str, index: usize, msg: ChatMessage) {
        let entry = self
            .slots
            .entry((conv_id.to_string(), index))
            .or_insert_with(|| VersionSlot {
                versions: Vec::new(),
                active: 0,
            });
        entry.versions.push(msg);
        entry.active = entry.versions.len().saturating_sub(1);
    }

    /// Move the active version by `delta` (`-1` or `+1`) and return the newly active message.
    pub fn switch(&mut self, conv_id: &str, index: usize, delta: isize) -> Option<ChatMessage> {
        let slot = self.slots.get_mut(&(conv_id.to_string(), index))?;
        if slot.versions.len() <= 1 {
            return None;
        }
        let len = slot.versions.len() as isize;
        let next = (slot.active as isize + delta).rem_euclid(len) as usize;
        slot.active = next;
        slot.versions.get(next).cloned()
    }

    /// Returns `(1-based active index, total versions)` when >1 version exists.
    pub fn info(&self, conv_id: &str, index: usize) -> Option<(usize, usize)> {
        let slot = self.slots.get(&(conv_id.to_string(), index))?;
        if slot.versions.len() > 1 {
            Some((slot.active + 1, slot.versions.len()))
        } else {
            None
        }
    }

    /// Discard any version slots at or after `from_index` (after truncation/edit).
    pub fn truncate_from(&mut self, conv_id: &str, from_index: usize) {
        self.slots
            .retain(|(cid, idx), _| cid != conv_id || *idx < from_index);
    }
}

/// Pure helper that builds a branched conversation cloned up to `up_to_inclusive`.
pub fn build_branched_conversation(
    source_title: &str,
    messages: &[ChatMessage],
    up_to_inclusive: usize,
) -> Option<Conversation> {
    if messages.is_empty() || up_to_inclusive >= messages.len() {
        return None;
    }
    let now = Utc::now().timestamp_millis();
    let cloned_msgs: Vec<_> = messages[..=up_to_inclusive]
        .iter()
        .map(|m| {
            let mut copy = m.clone();
            copy.id = Uuid::new_v4().to_string();
            copy.to_persisted()
        })
        .collect();
    let base = source_title.trim();
    let title = if base.is_empty() {
        "Branched Chat".to_string()
    } else if base.ends_with("(Branch)") {
        base.to_string()
    } else {
        format!("{base} (Branch)")
    };
    Some(Conversation {
        id: Uuid::new_v4().to_string(),
        messages: cloned_msgs,
        created_at: now,
        updated_at: now,
        title,
        r#type: Conversation::TYPE_CHAT.into(),
        shell_transcript: Vec::new(),
        pinned: false,
        folder_id: None,
    })
}

#[derive(Debug, Clone)]
pub struct PendingUndoDelete {
    pub conversation: Conversation,
    pub was_current: bool,
    pub expires_at: Instant,
    pub token: u64,
}

fn geometry_approx_eq(a: WindowGeometry, b: WindowGeometry) -> bool {
    (a.x - b.x).abs() <= 0.5
        && (a.y - b.y).abs() <= 0.5
        && (a.width - b.width).abs() <= 0.5
        && (a.height - b.height).abs() <= 0.5
}

#[derive(Debug, Default)]
pub struct GeometryDebouncer {
    last_saved: Option<WindowGeometry>,
    pending: Option<WindowGeometry>,
    revision: u64,
}

impl GeometryDebouncer {
    pub fn seed_saved(&mut self, geom: WindowGeometry) {
        self.last_saved = Some(geom);
        self.pending = None;
    }

    /// Record an observed window geometry. Returns `Some(revision)` if a new
    /// debounced save timer should be armed, or `None` if nothing changed.
    pub fn record(&mut self, geom: WindowGeometry) -> Option<u64> {
        if self.pending.is_some_and(|p| geometry_approx_eq(p, geom)) {
            return None;
        }
        if self.last_saved.is_some_and(|s| geometry_approx_eq(s, geom)) {
            if self.pending.is_some() {
                self.pending = None;
                self.revision = self.revision.wrapping_add(1);
            }
            return None;
        }
        self.pending = Some(geom);
        self.revision = self.revision.wrapping_add(1);
        Some(self.revision)
    }

    /// Take the pending geometry if no newer change superseded `expected_revision`.
    pub fn take_if_revision(&mut self, expected_revision: u64) -> Option<WindowGeometry> {
        if self.revision != expected_revision {
            return None;
        }
        let geom = self.pending.take()?;
        self.last_saved = Some(geom);
        Some(geom)
    }

    /// Immediately flush any unsaved pending geometry (used on shutdown).
    pub fn flush(&mut self) -> Option<WindowGeometry> {
        let geom = self.pending.take()?;
        self.revision = self.revision.wrapping_add(1);
        self.last_saved = Some(geom);
        Some(geom)
    }
}

#[derive(Debug)]
pub struct StreamRefreshThrottler {
    interval: Duration,
    last_sent: Option<Instant>,
    pending: bool,
}

impl StreamRefreshThrottler {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_sent: None,
            pending: false,
        }
    }

    /// Record a streaming delta. Returns `true` if the UI should refresh
    /// immediately; otherwise marks a pending throttled flush.
    pub fn on_delta(&mut self, now: Instant) -> bool {
        match self.last_sent {
            None => {
                self.last_sent = Some(now);
                self.pending = false;
                true
            }
            Some(prev) if now.saturating_duration_since(prev) >= self.interval => {
                self.last_sent = Some(now);
                self.pending = false;
                true
            }
            Some(_) => {
                self.pending = true;
                false
            }
        }
    }

    pub fn next_flush_delay(&self, now: Instant) -> Option<Duration> {
        if !self.pending {
            return None;
        }
        let elapsed = self
            .last_sent
            .map(|prev| now.saturating_duration_since(prev))
            .unwrap_or(self.interval);
        Some(self.interval.saturating_sub(elapsed))
    }

    pub fn mark_sent(&mut self, now: Instant) {
        self.last_sent = Some(now);
        self.pending = false;
    }

    pub fn take_pending(&mut self, now: Instant) -> bool {
        if self.pending {
            self.last_sent = Some(now);
            self.pending = false;
            true
        } else {
            false
        }
    }
}

pub struct AppController {
    pub runtime: tokio::runtime::Runtime,
    pub data_dir: PathBuf,
    pub settings: AppSettings,
    pub conversations_db: Arc<ConversationStore>,
    pub memory_store: Arc<MemoryStore>,
    pub task_store: Arc<TaskStore>,
    pub commitment_store: Arc<CommitmentStore>,
    pub run_ledger: Arc<RunLedgerStore>,
    pub trust_ledger: Arc<TrustLedgerStore>,
    pub heartbeat_store: Arc<HeartbeatStore>,
    pub gates: Arc<ConsentGates>,
    pub registry: Arc<ToolRegistry>,
    pub mcp_manager: Arc<McpServerManager>,
    pub pro_manager: Arc<ProManager>,
    pub engine: Arc<ChatTurnEngine>,
    pub _job_object: Option<Arc<WindowsJobObject>>,
    _single_instance: SingleInstanceGuard,
    _tray: Option<SystemTrayController>,
    _hotkey: Option<GlobalHotkey>,
    debug_server: Option<DesktopDebugServer>,
    shutdown_tx: watch::Sender<bool>,
    pub ui_tx: mpsc::UnboundedSender<UiNotification>,
    pub ui_rx: Mutex<Option<mpsc::UnboundedReceiver<UiNotification>>>,

    // Live UI/Chat State
    pub active_route: RwLock<AppRoute>,
    pub active_settings_section: RwLock<SettingsSection>,
    pub current_conversation_id: RwLock<String>,
    pub saved_conversations: RwLock<Arc<Vec<Conversation>>>,
    pub chat_messages: RwLock<Arc<Vec<ChatMessage>>>,
    pub pending_attachments: RwLock<Vec<Attachment>>,
    pub is_streaming: AtomicBool,
    pub stream_text: RwLock<String>,
    pub stream_reasoning: RwLock<String>,
    pub stream_status: RwLock<String>,
    pub fetched_models_cache: RwLock<HashMap<String, Vec<RemoteModelInfo>>>,
    pub mcp_statuses: RwLock<HashMap<String, McpServerStatus>>,
    turn_cancel_tx: Mutex<Option<watch::Sender<bool>>>,
    geometry_debouncer: Mutex<GeometryDebouncer>,
    geometry_timer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub message_versions: RwLock<MessageVersionStore>,
    pub pinned_conversation_ids: RwLock<HashSet<String>>,
    pub pending_undo_delete: Mutex<Option<PendingUndoDelete>>,
    undo_token_seq: AtomicU64,
    pub dynamic_ui_store: Arc<Mutex<DynamicUiStore>>,
    image_cache: Mutex<HashMap<u64, Arc<gpui_kit::Image>>>,
    pinned_notes: Arc<std::sync::Mutex<String>>,
    pub start_minimized: bool,
}

impl AppController {
    pub fn initialize(
        enable_debug_server: bool,
        start_minimized: bool,
    ) -> Result<Option<Arc<Self>>, String> {
        let data_dir = WindowsHost::data_dir();
        let (instance_outcome, mut instance_rx) = acquire_or_activate(&data_dir);
        let guard = match instance_outcome {
            SingleInstanceOutcome::ActivatedExisting => return Ok(None),
            SingleInstanceOutcome::Primary(g) => g,
        };

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("Tokio runtime error: {e}"))?;

        let secure_dir = WindowsHost::secure_dir(&data_dir);
        let dpapi = DpapiSettings::open_preserving_secrets(&secure_dir)
            .map_err(|e| format!("Failed opening encrypted store: {e}"))?;
        let store: Arc<dyn SettingsStore> = Arc::new(dpapi);
        let db_key = get_or_create_db_key(store.as_ref())
            .map_err(|e| format!("Failed resolving database key: {e}"))?;
        let db_path = WindowsHost::db_path(&data_dir);
        let conversations_db = Arc::new(
            ConversationStore::open(&db_path, &db_key)
                .map_err(|e| format!("Failed opening encrypted SQLCipher DB: {e}"))?,
        );

        let settings = AppSettings::new(store);
        let memory_store = Arc::new(MemoryStore::new(settings.clone()));
        let task_store = Arc::new(TaskStore::new(settings.clone()));
        let commitment_store = Arc::new(CommitmentStore::new(settings.clone()));
        let run_ledger = Arc::new(RunLedgerStore::new(settings.clone()));
        let trust_ledger = Arc::new(TrustLedgerStore::new(settings.clone()));
        let heartbeat_store = Arc::new(HeartbeatStore::new(settings.clone()));

        let (ui_tx, ui_rx) = mpsc::unbounded_channel();
        let ui_tx_gate = ui_tx.clone();
        let gates = Arc::new(ConsentGates::new(
            settings.clone(),
            Some(Arc::new(move |msg: &str| {
                show_windows_toast("Gestu Approval Required", msg);
                let _ = ui_tx_gate.send(UiNotification::WindowActivate);
                let _ = ui_tx_gate.send(UiNotification::Refresh);
            })),
        ));

        let job_object = WindowsJobObject::create().ok().map(Arc::new);
        let attach_job: Option<gestu_tools::registry::AttachToJobFn> =
            job_object.clone().map(|job| {
                let f: gestu_tools::registry::AttachToJobFn = Arc::new(move |pid| {
                    let _ = job.assign_pid(pid);
                });
                f
            });

        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(600))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        let pinned_notes = Arc::new(std::sync::Mutex::new(String::new()));
        let workspace_dir = default_documents_gestu_workspace();
        let tool_ctx = Arc::new(ToolContext {
            settings: settings.clone(),
            data_dir: data_dir.clone(),
            workspace_dir,
            conversation_id: settings.current_conversation_id(),
            unattended: false,
            pinned_notes: pinned_notes.clone(),
            http_client: http_client.clone(),
            memory_store: memory_store.clone(),
            task_store: task_store.clone(),
            commitment_store: commitment_store.clone(),
            trust_ledger: trust_ledger.clone(),
            gates: Some(gates.clone()),
            attach_child_pid: attach_job,
        });

        let registry = Arc::new(ToolRegistry::new(tool_ctx, all_builtin_tools()));
        let mcp_manager = Arc::new(McpServerManager::new(settings.clone()));
        let provisioner = ProKeyProvisioner::new(http_client.clone());
        let pro_manager = Arc::new(ProManager::new(settings.clone(), provisioner));
        let engine = Arc::new(ChatTurnEngine::new(http_client, Some(pro_manager.clone())));

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // Load conversations and select or create current
        let saved = conversations_db.list_conversations().unwrap_or_default();
        let (current_id, current_msgs, all_convs) = if let Some(cid) = settings.current_conversation_id()
            && let Some(existing) = saved.iter().find(|c| c.id == cid)
        {
            let msgs = existing.messages.iter().map(|m| m.to_chat_message()).collect();
            (existing.id.clone(), msgs, saved)
        } else if let Some(first) = saved.first() {
            settings.set_current_conversation_id(&first.id);
            let msgs = first.messages.iter().map(|m| m.to_chat_message()).collect();
            (first.id.clone(), msgs, saved)
        } else {
            let now = Utc::now().timestamp_millis();
            let fresh = Conversation {
                id: Uuid::new_v4().to_string(),
                messages: Vec::new(),
                created_at: now,
                updated_at: now,
                title: "New Chat".into(),
                r#type: Conversation::TYPE_CHAT.into(),
                shell_transcript: Vec::new(),
                pinned: false,
                folder_id: None,
            };
            let _ = conversations_db.upsert_conversation(&fresh);
            settings.set_current_conversation_id(&fresh.id);
            let id = fresh.id.clone();
            (id, Vec::new(), vec![fresh])
        };

        let initial_pinned: HashSet<String> = all_convs
            .iter()
            .filter(|c| c.pinned)
            .map(|c| c.id.clone())
            .collect();

        // Tray + Hotkey (disabled only if headless or fail-safe; non-fatal if missing)
        let icon_png = include_bytes!("../../../assets/icons/gestu-icon.png");
        let (tray, mut tray_rx) = SystemTrayController::start(icon_png);
        let (hotkey, mut hotkey_rx) = GlobalHotkey::register_ctrl_alt_space();

        let controller = Self {
            runtime,
            data_dir: data_dir.clone(),
            settings: settings.clone(),
            conversations_db,
            memory_store: memory_store.clone(),
            task_store: task_store.clone(),
            commitment_store: commitment_store.clone(),
            run_ledger: run_ledger.clone(),
            trust_ledger,
            heartbeat_store: heartbeat_store.clone(),
            gates: gates.clone(),
            registry: registry.clone(),
            mcp_manager: mcp_manager.clone(),
            pro_manager: pro_manager.clone(),
            engine: engine.clone(),
            _job_object: job_object,
            _single_instance: guard,
            _tray: Some(tray),
            _hotkey: Some(hotkey),
            debug_server: None,
            shutdown_tx,
            ui_tx: ui_tx.clone(),
            ui_rx: Mutex::new(Some(ui_rx)),
            active_route: RwLock::new(AppRoute::Chat),
            active_settings_section: RwLock::new(SettingsSection::Providers),
            current_conversation_id: RwLock::new(current_id),
            saved_conversations: RwLock::new(Arc::new(all_convs)),
            chat_messages: RwLock::new(Arc::new(current_msgs)),
            pending_attachments: RwLock::new(Vec::new()),
            is_streaming: AtomicBool::new(false),
            stream_text: RwLock::new(String::new()),
            stream_reasoning: RwLock::new(String::new()),
            stream_status: RwLock::new(String::new()),
            fetched_models_cache: RwLock::new(HashMap::new()),
            mcp_statuses: RwLock::new(HashMap::new()),
            turn_cancel_tx: Mutex::new(None),
            geometry_debouncer: Mutex::new(GeometryDebouncer::default()),
            geometry_timer: Mutex::new(None),
            message_versions: RwLock::new(MessageVersionStore::default()),
            pinned_conversation_ids: RwLock::new(initial_pinned),
            pending_undo_delete: Mutex::new(None),
            undo_token_seq: AtomicU64::new(1),
            dynamic_ui_store: Arc::new(Mutex::new(DynamicUiStore::default())),
            image_cache: Mutex::new(HashMap::new()),
            pinned_notes,
            start_minimized,
        };

        let arc_tmp = Arc::new(controller);
        // Note: Start debug server cleanly using Arc<Self> if enabled
        let arc_ctrl = if enable_debug_server || std::env::var("GESTU_DEBUG_SERVER").as_deref() == Ok("1") {
            let mut mutable = Arc::try_unwrap(arc_tmp).ok().expect("unique right after init");
            let weak_slot: Arc<RwLock<Option<std::sync::Weak<Self>>>> = Arc::new(RwLock::new(None));
            let bridge = Arc::new(ControllerDebugBridge {
                target: weak_slot.clone(),
            });
            mutable.debug_server = DesktopDebugServer::start(&data_dir, bridge).ok();
            let arc = Arc::new(mutable);
            *weak_slot.write().expect("weak lock") = Some(Arc::downgrade(&arc));
            arc
        } else {
            arc_tmp
        };

        // Spawn scheduler + MCP initial sync + gate/tray/hotkey forwarders inside Tokio runtime
        let sched_deps = Arc::new(SchedulerDeps {
            settings: arc_ctrl.settings.clone(),
            task_store: arc_ctrl.task_store.clone(),
            commitment_store: arc_ctrl.commitment_store.clone(),
            run_ledger: arc_ctrl.run_ledger.clone(),
            heartbeat_store: arc_ctrl.heartbeat_store.clone(),
            memory_store: arc_ctrl.memory_store.clone(),
            engine: arc_ctrl.engine.clone(),
            registry: arc_ctrl.registry.clone(),
            pro: arc_ctrl.pro_manager.clone(),
        });
        arc_ctrl.runtime.spawn(async move {
            spawn_scheduler(sched_deps, shutdown_rx);
        });

        // Initial MCP sync
        let mcp_ctrl = arc_ctrl.clone();
        arc_ctrl.runtime.spawn(async move {
            mcp_ctrl.mcp_manager.sync_all(&mcp_ctrl.registry).await;
            let st = mcp_ctrl.mcp_manager.status_snapshot().await;
            *mcp_ctrl.mcp_statuses.write().expect("mcp status") = st;
            let _ = mcp_ctrl.ui_tx.send(UiNotification::Refresh);
        });

        // Background forwarders: single-instance, tray, hotkey, consent gate updates
        let ui_tx_fwd = arc_ctrl.ui_tx.clone();
        arc_ctrl.runtime.spawn(async move {
            while instance_rx.recv().await.is_some() {
                let _ = ui_tx_fwd.send(UiNotification::WindowActivate);
            }
        });
        let ui_tx_tray = arc_ctrl.ui_tx.clone();
        arc_ctrl.runtime.spawn(async move {
            while let Some(act) = tray_rx.recv().await {
                match act {
                    TrayAction::Open => { let _ = ui_tx_tray.send(UiNotification::WindowActivate); }
                    TrayAction::NewChat => {
                        let _ = ui_tx_tray.send(UiNotification::WindowActivate);
                        let _ = ui_tx_tray.send(UiNotification::NewChat);
                    }
                    TrayAction::Settings => {
                        let _ = ui_tx_tray.send(UiNotification::WindowActivate);
                        let _ = ui_tx_tray.send(UiNotification::Navigate(AppRoute::Settings));
                    }
                    TrayAction::Quit => { let _ = ui_tx_tray.send(UiNotification::Quit); }
                }
            }
        });
        let ui_tx_hk = arc_ctrl.ui_tx.clone();
        arc_ctrl.runtime.spawn(async move {
            while hotkey_rx.recv().await.is_some() {
                let _ = ui_tx_hk.send(UiNotification::WindowActivate);
            }
        });

        // Watch all 5 gate channels to trigger instant banner refresh
        for mut rx in [
            arc_ctrl.gates.action.subscribe(),
            arc_ctrl.gates.root.subscribe(),
            arc_ctrl.gates.memory.subscribe(),
            arc_ctrl.gates.plan.subscribe(),
            arc_ctrl.gates.soul.subscribe(),
        ] {
            let tx_g = arc_ctrl.ui_tx.clone();
            arc_ctrl.runtime.spawn(async move {
                while rx.changed().await.is_ok() {
                    let _ = tx_g.send(UiNotification::Refresh);
                }
            });
        }

        Ok(Some(arc_ctrl))
    }

    pub fn current_palette(&self, system_is_dark: bool) -> GestuPalette {
        palette_for(
            self.settings.theme_mode(),
            self.settings.canvas_background(),
            &self.settings.custom_canvas_color_hex(),
            &self.settings.custom_theme_primary_hex(),
            &self.settings.custom_theme_secondary_hex(),
            &self.settings.custom_theme_background_hex(),
            system_is_dark,
        )
    }

    pub fn load_geometry(&self) -> WindowGeometry {
        let geom = WindowsHost::load_window_geometry(&self.data_dir);
        self.geometry_debouncer.lock().expect("geom").seed_saved(geom);
        geom
    }

    pub fn save_geometry(&self, geom: WindowGeometry) {
        WindowsHost::save_window_geometry(&self.data_dir, geom);
    }

    pub fn schedule_geometry_save(self: &Arc<Self>, geom: WindowGeometry) {
        let rev = {
            let mut guard = self.geometry_debouncer.lock().expect("geom");
            guard.record(geom)
        };
        let Some(rev) = rev else {
            return;
        };
        let this = Arc::clone(self);
        let handle = self.runtime.spawn(async move {
            tokio::time::sleep(GEOMETRY_SAVE_DEBOUNCE).await;
            let to_save = {
                let mut guard = this.geometry_debouncer.lock().expect("geom");
                guard.take_if_revision(rev)
            };
            if let Some(g) = to_save {
                this.save_geometry(g);
            }
        });
        let mut timer_guard = self.geometry_timer.lock().expect("geom timer");
        if let Some(prev) = timer_guard.replace(handle) {
            prev.abort();
        }
    }

    pub fn flush_pending_geometry(&self) {
        if let Some(prev) = self.geometry_timer.lock().expect("geom timer").take() {
            prev.abort();
        }
        let to_save = {
            let mut guard = self.geometry_debouncer.lock().expect("geom");
            guard.flush()
        };
        if let Some(g) = to_save {
            self.save_geometry(g);
        }
    }

    pub fn active_service_instance(&self) -> Option<ServiceInstance> {
        let instances = self.settings.configured_service_instances();
        let cur_id = self.settings.current_service_id();
        instances
            .iter()
            .find(|i| i.instance_id == cur_id)
            .or_else(|| instances.first())
            .cloned()
    }

    pub fn active_provider_label(&self) -> (String, String) {
        if let Some(inst) = self.active_service_instance() {
            let pname = self.pro_manager.display_name_for_instance(&inst);
            let model = self
                .pro_manager
                .managed_prompt_alias(&inst)
                .unwrap_or_else(|| {
                    let m = self.settings.instance_effective_model_id(&inst.instance_id);
                    if m.is_empty() {
                        service_by_id(&inst.service_id)
                            .default_model
                            .unwrap_or("unselected")
                            .to_string()
                    } else {
                        m
                    }
                });
            (pname, model)
        } else {
            ("No Provider Configured".into(), "Add in Settings".into())
        }
    }

    pub fn new_conversation(&self) {
        let now = Utc::now().timestamp_millis();
        let fresh = Conversation {
            id: Uuid::new_v4().to_string(),
            messages: Vec::new(),
            created_at: now,
            updated_at: now,
            title: "New Chat".into(),
            r#type: Conversation::TYPE_CHAT.into(),
            shell_transcript: Vec::new(),
            pinned: false,
            folder_id: None,
        };
        let _ = self.conversations_db.upsert_conversation(&fresh);
        self.settings.set_current_conversation_id(&fresh.id);
        *self.current_conversation_id.write().expect("conv id") = fresh.id;
        *self.chat_messages.write().expect("msgs") = Arc::new(Vec::new());
        *self.saved_conversations.write().expect("convs") =
            Arc::new(self.conversations_db.list_conversations().unwrap_or_default());
        *self.active_route.write().expect("route") = AppRoute::Chat;
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn select_conversation(&self, id: &str) {
        if let Ok(Some(conv)) = self.conversations_db.get_conversation(id) {
            self.settings.set_current_conversation_id(id);
            *self.current_conversation_id.write().expect("conv id") = id.to_string();
            *self.chat_messages.write().expect("msgs") =
                Arc::new(conv.messages.iter().map(|m| m.to_chat_message()).collect());
            *self.active_route.write().expect("route") = AppRoute::Chat;
            let _ = self.ui_tx.send(UiNotification::Refresh);
        }
    }

    pub fn rename_conversation(&self, id: &str, new_title: &str) {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return;
        }
        let _ = self.conversations_db.rename_conversation(id, trimmed);
        *self.saved_conversations.write().expect("convs") =
            Arc::new(self.conversations_db.list_conversations().unwrap_or_default());
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn toggle_pin_conversation(&self, id: &str) {
        let mut pins = self.pinned_conversation_ids.write().expect("pins");
        if !pins.remove(id) {
            pins.insert(id.to_string());
        }
        drop(pins);
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn is_conversation_pinned(&self, id: &str) -> bool {
        self.pinned_conversation_ids
            .read()
            .expect("pins")
            .contains(id)
    }

    #[allow(dead_code)]
    pub fn delete_conversation(&self, id: &str) {
        let _ = self.conversations_db.delete_conversation(id);
        let list = self.conversations_db.list_conversations().unwrap_or_default();
        let was_current = *self.current_conversation_id.read().expect("cid") == id;
        *self.saved_conversations.write().expect("convs") = Arc::new(list);
        if was_current {
            if let Some(first) = self.saved_conversations.read().expect("convs").first().cloned() {
                self.select_conversation(&first.id);
            } else {
                self.new_conversation();
            }
        } else {
            let _ = self.ui_tx.send(UiNotification::Refresh);
        }
    }

    pub fn delete_conversation_with_undo(self: &Arc<Self>, id: &str) {
        let snapshot = self.conversations_db.get_conversation(id).ok().flatten();
        let was_current = *self.current_conversation_id.read().expect("cid") == id;
        self.delete_conversation(id);

        if let Some(conv) = snapshot {
            let token = self.undo_token_seq.fetch_add(1, Ordering::SeqCst);
            *self.pending_undo_delete.lock().expect("undo") = Some(PendingUndoDelete {
                conversation: conv,
                was_current,
                expires_at: Instant::now() + UNDO_DELETE_DURATION,
                token,
            });
            let this = Arc::clone(self);
            self.runtime.spawn(async move {
                tokio::time::sleep(UNDO_DELETE_DURATION).await;
                let cleared = {
                    let mut guard = this.pending_undo_delete.lock().expect("undo");
                    if guard.as_ref().is_some_and(|p| p.token == token) {
                        *guard = None;
                        true
                    } else {
                        false
                    }
                };
                if cleared {
                    let _ = this.ui_tx.send(UiNotification::Refresh);
                }
            });
            let _ = self.ui_tx.send(UiNotification::Refresh);
        }
    }

    pub fn undo_last_delete(&self) {
        let pending = self.pending_undo_delete.lock().expect("undo").take();
        if let Some(item) = pending
            && Instant::now() <= item.expires_at
        {
            let id = item.conversation.id.clone();
            let _ = self.conversations_db.upsert_conversation(&item.conversation);
            *self.saved_conversations.write().expect("convs") =
                Arc::new(self.conversations_db.list_conversations().unwrap_or_default());
            if item.was_current {
                self.select_conversation(&id);
            } else {
                let _ = self.ui_tx.send(UiNotification::Refresh);
            }
        }
    }

    pub fn active_undo_delete_title(&self) -> Option<String> {
        let mut guard = self.pending_undo_delete.lock().expect("undo");
        if let Some(item) = guard.as_ref() {
            if Instant::now() <= item.expires_at {
                return Some(if item.conversation.title.trim().is_empty() {
                    "Untitled chat".to_string()
                } else {
                    item.conversation.title.clone()
                });
            }
            *guard = None;
        }
        None
    }

    #[allow(dead_code)]
    pub fn export_conversation_markdown(&self, id: &str) -> Result<PathBuf, String> {
        let conv = self
            .conversations_db
            .get_conversation(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Conversation not found".to_string())?;
        let md = ConversationStore::export_markdown(&conv);
        let out_dir = default_documents_gestu_workspace();
        let out_path = out_dir.join(format!("gestu-chat-{}.md", &conv.id[..8.min(conv.id.len())]));
        std::fs::write(&out_path, md).map_err(|e| e.to_string())?;
        Ok(out_path)
    }

    pub fn export_conversation_markdown_to_path(
        &self,
        id: &str,
        out_path: &std::path::Path,
    ) -> Result<(), String> {
        let conv = self
            .conversations_db
            .get_conversation(id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Conversation not found".to_string())?;
        let md = ConversationStore::export_markdown(&conv);
        std::fs::write(out_path, md).map_err(|e| e.to_string())
    }

    pub fn add_attachment_from_image_bytes(
        &self,
        bytes: &[u8],
        file_name: Option<String>,
    ) -> Result<(), String> {
        let img = image::load_from_memory(bytes).map_err(|e| format!("Invalid image: {e}"))?;
        let resized = if img.width() > 800 || img.height() > 800 {
            img.resize(800, 800, image::imageops::FilterType::Triangle)
        } else {
            img
        };
        let rgb = resized.to_rgb8();
        let mut out = Cursor::new(Vec::new());
        JpegEncoder::new_with_quality(&mut out, 75)
            .encode_image(&rgb)
            .map_err(|e| format!("JPEG encode: {e}"))?;
        let final_bytes = out.into_inner();
        let att = Attachment {
            size_bytes: final_bytes.len() as i64,
            data: BASE64.encode(final_bytes),
            mime_type: "image/jpeg".to_string(),
            file_name: file_name.or_else(|| Some("pasted-image.jpg".to_string())),
            uri: None,
        };
        self.pending_attachments.write().expect("att").push(att);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    pub fn gpui_image_for_attachment(&self, att: &Attachment) -> Option<Arc<gpui_kit::Image>> {
        if !att.mime_type.starts_with("image/") || att.data.is_empty() {
            return None;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        att.mime_type.hash(&mut hasher);
        att.data.hash(&mut hasher);
        let key = hasher.finish();

        if let Some(cached) = self.image_cache.lock().expect("img cache").get(&key) {
            return Some(Arc::clone(cached));
        }

        let bytes = BASE64.decode(&att.data).ok()?;
        let fmt = match att.mime_type.to_ascii_lowercase().as_str() {
            "image/png" => gpui_kit::ImageFormat::Png,
            "image/webp" => gpui_kit::ImageFormat::Webp,
            "image/gif" => gpui_kit::ImageFormat::Gif,
            "image/bmp" => gpui_kit::ImageFormat::Bmp,
            _ => gpui_kit::ImageFormat::Jpeg,
        };
        let img = Arc::new(gpui_kit::Image::from_bytes(fmt, bytes));
        let mut cache = self.image_cache.lock().expect("img cache");
        if cache.len() > 128 {
            cache.clear();
        }
        cache.insert(key, Arc::clone(&img));
        Some(img)
    }

    pub fn add_attachment_from_path(&self, path: &std::path::Path) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("Failed to read file: {e}"))?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let (mime, final_bytes) = if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp") {
            let img = image::load_from_memory(&bytes).map_err(|e| format!("Invalid image: {e}"))?;
            let resized = if img.width() > 800 || img.height() > 800 {
                img.resize(800, 800, image::imageops::FilterType::Triangle)
            } else {
                img
            };
            let rgb = resized.to_rgb8();
            let mut out = Cursor::new(Vec::new());
            JpegEncoder::new_with_quality(&mut out, 75)
                .encode_image(&rgb)
                .map_err(|e| format!("JPEG encode: {e}"))?;
            ("image/jpeg".to_string(), out.into_inner())
        } else if ext == "pdf" {
            ("application/pdf".to_string(), bytes)
        } else if matches!(
            ext.as_str(),
            "txt" | "md" | "rs" | "kt" | "py" | "js" | "ts" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css" | "csv" | "log"
        ) {
            ("text/plain".to_string(), bytes)
        } else {
            ("application/octet-stream".to_string(), bytes)
        };

        let att = Attachment {
            size_bytes: final_bytes.len() as i64,
            data: BASE64.encode(final_bytes),
            mime_type: mime,
            file_name,
            uri: Some(path.display().to_string()),
        };
        self.pending_attachments.write().expect("att").push(att);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    pub fn remove_pending_attachment(&self, idx: usize) {
        let mut guard = self.pending_attachments.write().expect("att");
        if idx < guard.len() {
            guard.remove(idx);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn stop_streaming(&self) {
        if let Some(tx) = self.turn_cancel_tx.lock().expect("cancel").take() {
            let _ = tx.send(true);
        }
    }

    pub fn submit_ui_callback(
        self: &Arc<Self>,
        event: String,
        fields: HashMap<String, String>,
    ) {
        let mut pairs: Vec<(&String, &String)> = fields.iter().collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        let summary = if pairs.is_empty() {
            format!("[UI Action: {event}]")
        } else {
            let joined = pairs
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("[UI Action: {event}] {joined}")
        };
        self.send_user_message(summary);
    }

    pub fn send_user_message(self: &Arc<Self>, raw_text: String) {
        let trimmed = raw_text.trim().to_string();
        let attachments = std::mem::take(&mut *self.pending_attachments.write().expect("att"));
        if trimmed.is_empty() && attachments.is_empty() {
            return;
        }
        if self.is_streaming.swap(true, Ordering::SeqCst) {
            return;
        }

        let conv_id = self.current_conversation_id.read().expect("cid").clone();
        let user_msg = ChatMessage {
            id: Uuid::new_v4().to_string(),
            role: ChatRole::User,
            parts: vec![MessagePart::Text(trimmed.clone())],
            attachments,
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: Utc::now().timestamp_millis(),
            stat: None,
            created_files: Vec::new(),
        };

        let history_snapshot = {
            let mut guard = self.chat_messages.write().expect("msgs");
            let list = Arc::make_mut(&mut *guard);
            list.push(user_msg.clone());
            list.clone()
        };

        let next_idx = (history_snapshot.len() - 1) as i64;
        let _ = self
            .conversations_db
            .upsert_message(&conv_id, next_idx, &user_msg.to_persisted());
        if history_snapshot.len() == 1 && !trimmed.is_empty() {
            let title: String = trimmed.chars().take(48).collect();
            let _ = self.conversations_db.rename_conversation(&conv_id, &title);
            *self.saved_conversations.write().expect("convs") =
                Arc::new(self.conversations_db.list_conversations().unwrap_or_default());
        }

        self.spawn_turn_from_history(conv_id, history_snapshot, None);
    }

    pub fn edit_and_resend_message(self: &Arc<Self>, msg_index: usize, new_text: String) {
        let trimmed = new_text.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        if self.is_streaming.swap(true, Ordering::SeqCst) {
            return;
        }

        let conv_id = self.current_conversation_id.read().expect("cid").clone();
        let history_snapshot = {
            let mut guard = self.chat_messages.write().expect("msgs");
            let list = Arc::make_mut(&mut *guard);
            if msg_index >= list.len() || list[msg_index].role != ChatRole::User {
                self.is_streaming.store(false, Ordering::SeqCst);
                return;
            }
            let preserved_att = list[msg_index].attachments.clone();
            list.truncate(msg_index);
            let edited = ChatMessage {
                id: Uuid::new_v4().to_string(),
                role: ChatRole::User,
                parts: vec![MessagePart::Text(trimmed)],
                attachments: preserved_att,
                ui_submission: None,
                pending: false,
                fallback_service_name: None,
                status_note: false,
                responses_id: None,
                timestamp_epoch_ms: Utc::now().timestamp_millis(),
                stat: None,
                created_files: Vec::new(),
            };
            list.push(edited);
            list.clone()
        };

        self.message_versions
            .write()
            .expect("vers")
            .truncate_from(&conv_id, msg_index);
        self.rewrite_persisted_messages(&conv_id, &history_snapshot);
        self.spawn_turn_from_history(conv_id, history_snapshot, None);
    }

    pub fn regenerate_assistant_message(self: &Arc<Self>, msg_index: usize) {
        if self.is_streaming.swap(true, Ordering::SeqCst) {
            return;
        }
        let conv_id = self.current_conversation_id.read().expect("cid").clone();
        let (existing_msg, history_snapshot) = {
            let mut guard = self.chat_messages.write().expect("msgs");
            let list = Arc::make_mut(&mut *guard);
            if msg_index >= list.len() || list[msg_index].role != ChatRole::Assistant {
                self.is_streaming.store(false, Ordering::SeqCst);
                return;
            }
            let existing = list[msg_index].clone();
            list.truncate(msg_index);
            if list.is_empty() {
                list.push(existing);
                self.is_streaming.store(false, Ordering::SeqCst);
                return;
            }
            (existing, list.clone())
        };

        {
            let mut vers = self.message_versions.write().expect("vers");
            vers.truncate_from(&conv_id, msg_index + 1);
            if !existing_msg.status_note {
                vers.record_existing(&conv_id, msg_index, existing_msg);
            }
        }
        self.rewrite_persisted_messages(&conv_id, &history_snapshot);
        self.spawn_turn_from_history(conv_id, history_snapshot, Some(msg_index));
    }

    pub fn retry_failed_message(self: &Arc<Self>, msg_index: usize) {
        if self.is_streaming.swap(true, Ordering::SeqCst) {
            return;
        }
        let conv_id = self.current_conversation_id.read().expect("cid").clone();
        let history_snapshot = {
            let mut guard = self.chat_messages.write().expect("msgs");
            let list = Arc::make_mut(&mut *guard);
            if msg_index >= list.len() {
                self.is_streaming.store(false, Ordering::SeqCst);
                return;
            }
            list.truncate(msg_index);
            if list.is_empty() {
                self.is_streaming.store(false, Ordering::SeqCst);
                return;
            }
            list.clone()
        };
        self.rewrite_persisted_messages(&conv_id, &history_snapshot);
        self.spawn_turn_from_history(conv_id, history_snapshot, None);
    }

    pub fn switch_message_version(&self, msg_index: usize, delta: isize) {
        if self.is_streaming.load(Ordering::SeqCst) {
            return;
        }
        let conv_id = self.current_conversation_id.read().expect("cid").clone();
        let Some(chosen) = self
            .message_versions
            .write()
            .expect("vers")
            .switch(&conv_id, msg_index, delta)
        else {
            return;
        };
        {
            let mut guard = self.chat_messages.write().expect("msgs");
            let list = Arc::make_mut(&mut *guard);
            if msg_index < list.len() {
                list[msg_index] = chosen.clone();
            } else {
                return;
            }
        }
        let _ = self.conversations_db.upsert_message(
            &conv_id,
            msg_index as i64,
            &chosen.to_persisted(),
        );
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn message_version_info(&self, msg_index: usize) -> Option<(usize, usize)> {
        let conv_id = self.current_conversation_id.read().expect("cid").clone();
        self.message_versions
            .read()
            .expect("vers")
            .info(&conv_id, msg_index)
    }

    pub fn branch_conversation_from(&self, msg_index: usize) -> Option<String> {
        let cur_id = self.current_conversation_id.read().expect("cid").clone();
        let source_title = self
            .saved_conversations
            .read()
            .expect("convs")
            .iter()
            .find(|c| c.id == cur_id)
            .map(|c| c.title.clone())
            .unwrap_or_else(|| "Chat".into());
        let msgs = Arc::clone(&*self.chat_messages.read().expect("msgs"));
        let branched = build_branched_conversation(&source_title, &msgs, msg_index)?;
        let new_id = branched.id.clone();
        let _ = self.conversations_db.upsert_conversation(&branched);
        self.settings.set_current_conversation_id(&new_id);
        *self.current_conversation_id.write().expect("conv id") = new_id.clone();
        *self.chat_messages.write().expect("msgs") = Arc::new(
            branched
                .messages
                .iter()
                .map(|m| m.to_chat_message())
                .collect(),
        );
        *self.saved_conversations.write().expect("convs") =
            Arc::new(self.conversations_db.list_conversations().unwrap_or_default());
        *self.active_route.write().expect("route") = AppRoute::Chat;
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Some(new_id)
    }

    fn rewrite_persisted_messages(&self, conv_id: &str, messages: &[ChatMessage]) {
        if let Ok(Some(mut conv)) = self.conversations_db.get_conversation(conv_id) {
            conv.messages = messages.iter().map(|m| m.to_persisted()).collect();
            conv.updated_at = Utc::now().timestamp_millis();
            let _ = self.conversations_db.upsert_conversation(&conv);
        }
    }

    fn spawn_turn_from_history(
        self: &Arc<Self>,
        conv_id: String,
        history_snapshot: Vec<ChatMessage>,
        version_slot: Option<usize>,
    ) {
        *self.stream_text.write().expect("stext") = String::new();
        *self.stream_reasoning.write().expect("sreas") = String::new();
        *self.stream_status.write().expect("sstat") = "Thinking...".into();
        let _ = self.ui_tx.send(UiNotification::Refresh);

        let (cancel_tx, cancel_rx) = watch::channel(false);
        *self.turn_cancel_tx.lock().expect("cancel") = Some(cancel_tx);

        let this = self.clone();
        self.runtime.spawn(async move {
            let candidates = this.build_candidates();
            let sys_prompt = candidates
                .first()
                .map(|c| this.build_system_prompt_for(c));
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

            let this_ev = this.clone();
            let fwd = tokio::spawn(async move {
                let mut throttler = StreamRefreshThrottler::new(STREAM_REFRESH_INTERVAL);
                let mut flush_timer: Option<std::pin::Pin<Box<tokio::time::Sleep>>> = None;

                loop {
                    tokio::select! {
                        biased;
                        maybe_ev = ev_rx.recv() => {
                            let Some(first_ev) = maybe_ev else {
                                if throttler.take_pending(Instant::now()) {
                                    let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                                }
                                break;
                            };

                            let mut immediate_refresh = false;
                            let mut had_delta = false;
                            let mut next_ev = Some(first_ev);

                            while let Some(ev) = next_ev {
                                match ev {
                                    TurnEvent::Status(s) => {
                                        *this_ev.stream_status.write().expect("sstat") = s;
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::TextDelta(t) => {
                                        this_ev.stream_text.write().expect("stext").push_str(&t);
                                        had_delta = true;
                                    }
                                    TurnEvent::ReasoningDelta(r) => {
                                        this_ev
                                            .stream_reasoning
                                            .write()
                                            .expect("sreas")
                                            .push_str(&r);
                                        had_delta = true;
                                    }
                                    TurnEvent::ToolCallStarted { name, .. } => {
                                        *this_ev.stream_status.write().expect("sstat") =
                                            format!("Running {name}...");
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::MessageAppended(msg) => {
                                        *this_ev.stream_text.write().expect("stext") =
                                            String::new();
                                        *this_ev.stream_reasoning.write().expect("sreas") =
                                            String::new();
                                        let idx = {
                                            let mut guard =
                                                this_ev.chat_messages.write().expect("msgs");
                                            let list = Arc::make_mut(&mut *guard);
                                            let idx = list.len();
                                            list.push((*msg).clone());
                                            idx
                                        };
                                        if let Some(slot_idx) = version_slot
                                            && idx == slot_idx
                                            && msg.role == ChatRole::Assistant
                                        {
                                            this_ev
                                                .message_versions
                                                .write()
                                                .expect("vers")
                                                .push_new_version(&conv_id, slot_idx, (*msg).clone());
                                        }
                                        let _ = this_ev.conversations_db.upsert_message(
                                            &conv_id,
                                            idx as i64,
                                            &msg.to_persisted(),
                                        );
                                        immediate_refresh = true;
                                    }
                                    TurnEvent::Failed(err_msg) => {
                                        let err_note = ChatMessage {
                                            id: Uuid::new_v4().to_string(),
                                            role: ChatRole::Assistant,
                                            parts: vec![MessagePart::Text(format!(
                                                "Error: {err_msg}"
                                            ))],
                                            attachments: Vec::new(),
                                            ui_submission: None,
                                            pending: false,
                                            fallback_service_name: None,
                                            status_note: true,
                                            responses_id: None,
                                            timestamp_epoch_ms: Utc::now().timestamp_millis(),
                                            stat: None,
                                            created_files: Vec::new(),
                                        };
                                        let idx = {
                                            let mut guard =
                                                this_ev.chat_messages.write().expect("msgs");
                                            let list = Arc::make_mut(&mut *guard);
                                            let idx = list.len() as i64;
                                            list.push(err_note.clone());
                                            idx
                                        };
                                        let _ = this_ev.conversations_db.upsert_message(
                                            &conv_id,
                                            idx,
                                            &err_note.to_persisted(),
                                        );
                                        immediate_refresh = true;
                                    }
                                    _ => {}
                                }
                                next_ev = ev_rx.try_recv().ok();
                            }

                            let now = Instant::now();
                            if immediate_refresh {
                                throttler.mark_sent(now);
                                flush_timer = None;
                                let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                            } else if had_delta {
                                if throttler.on_delta(now) {
                                    flush_timer = None;
                                    let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                                } else if flush_timer.is_none()
                                    && let Some(delay) = throttler.next_flush_delay(now)
                                {
                                    flush_timer = Some(Box::pin(tokio::time::sleep(delay)));
                                }
                            }
                        }
                        _ = async {
                            if let Some(timer) = flush_timer.as_mut() {
                                timer.await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        } => {
                            flush_timer = None;
                            if throttler.take_pending(Instant::now()) {
                                let _ = this_ev.ui_tx.send(UiNotification::Refresh);
                            }
                        }
                    }
                }
            });

            let _ = this
                .engine
                .run_turn(
                    TurnParams {
                        candidates,
                        history: history_snapshot,
                        system_prompt: sys_prompt,
                        request_timeout: Some(Duration::from_secs(180)),
                        allow_tools: true,
                    },
                    Some(this.registry.as_ref()),
                    Some(&ev_tx),
                    Some(&cancel_rx),
                )
                .await;

            drop(ev_tx);
            let _ = fwd.await;
            this.is_streaming.store(false, Ordering::SeqCst);
            *this.stream_status.write().expect("sstat") = String::new();
            *this.saved_conversations.write().expect("convs") =
                Arc::new(this.conversations_db.list_conversations().unwrap_or_default());
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }

    fn build_candidates(&self) -> Vec<ProviderCandidate> {
        let instances = self.settings.configured_service_instances();
        let cur_id = self.settings.current_service_id();

        let mut ordered = Vec::new();
        if let Some(primary) = instances.iter().find(|i| i.instance_id == cur_id) {
            ordered.push(primary.clone());
        }
        for inst in instances {
            if inst.instance_id != cur_id && self.settings.service_instance_enabled(&inst.instance_id) {
                ordered.push(inst);
            }
        }

        ordered
            .into_iter()
            .map(|inst| {
                let svc = service_by_id(&inst.service_id);
                let managed_url = self.pro_manager.managed_base_url_for_service(&svc);
                let api_key = if managed_url.is_some() {
                    self.pro_manager.virtual_key()
                } else {
                    self.settings.instance_api_key(&inst.instance_id)
                };
                let model_id = self
                    .pro_manager
                    .managed_prompt_alias(&inst)
                    .unwrap_or_else(|| {
                        let m = self.settings.instance_effective_model_id(&inst.instance_id);
                        if m.is_empty() {
                            svc.default_model.unwrap_or("").to_string()
                        } else {
                            m
                        }
                    });
                let base_url = managed_url
                    .clone()
                    .unwrap_or_else(|| self.settings.instance_base_url(&inst.instance_id));
                let fallback_name = self.pro_manager.display_name_for_instance(&inst);
                ProviderCandidate {
                    instance_id: inst.instance_id.clone(),
                    service: svc,
                    credentials: ServiceCredentials {
                        api_key,
                        model_id,
                        base_url,
                        thinking_effort: self.settings.instance_thinking_mode(&inst.instance_id),
                        is_managed_route: managed_url.is_some(),
                        is_free_managed_route: false,
                    },
                    fallback_display_name: Some(fallback_name),
                }
            })
            .collect()
    }

    fn build_system_prompt_for(&self, active: &ProviderCandidate) -> String {
        let all_mem = self.memory_store.get_all_memories();
        let (mut general, mut pref, mut learn, mut err) = (vec![], vec![], vec![], vec![]);
        for m in all_mem {
            match m.category {
                MemoryCategory::General => general.push(m),
                MemoryCategory::Preference => pref.push(m),
                MemoryCategory::Learning => learn.push(m),
                MemoryCategory::Error => err.push(m),
            }
        }
        let hb_additions = self.task_store.heartbeat_additions();
        let folders: Vec<String> = self
            .settings
            .shared_folders()
            .into_iter()
            .map(|f| f.path)
            .collect();
        let (cat, loaded) = self.registry.catalog_sections();
        let notes = self.pinned_notes.lock().expect("notes").clone();
        let rt = ChatPromptRuntimeContext {
            platform: "Windows".into(),
            model_id: active.credentials.model_id.clone(),
            provider_name: active.service.display_name.to_string(),
        };
        build_chat_system_prompt(&ChatSystemPromptParams {
            variant: Some(SystemPromptVariant::ChatRemote),
            soul: &self.settings.soul_text(),
            has_tools: true,
            memory_enabled: self.settings.is_memory_enabled(),
            scheduling_enabled: self.settings.is_scheduling_enabled(),
            memory_instructions: &self.settings.memory_instructions(),
            general_memories: &general,
            preference_memories: &pref,
            learning_memories: &learn,
            error_memories: &err,
            heartbeat_additions: &hb_additions,
            shared_folders: &folders,
            on_managed_route: active.credentials.is_managed_route,
            tool_catalog_section: cat.as_deref(),
            loaded_tools_section: loaded.as_deref(),
            pinned_notes: (!notes.trim().is_empty()).then_some(notes.as_str()),
            runtime: Some(&rt),
        })
    }

    pub fn add_service_instance(&self, service_id: &str) -> ServiceInstance {
        let iid = self.settings.generate_instance_id(service_id);
        let svc = service_by_id(service_id);
        if let Some(def) = svc.default_model {
            self.settings.set_instance_model_id(&iid, def);
        }
        let mut list = self.settings.configured_service_instances();
        let inst = ServiceInstance {
            instance_id: iid.clone(),
            service_id: service_id.to_string(),
        };
        list.push(inst.clone());
        self.settings.set_configured_service_instances(&list);
        self.settings.set_current_service_id(&iid);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        inst
    }

    pub fn remove_service_instance(&self, instance_id: &str) {
        let mut list = self.settings.configured_service_instances();
        list.retain(|i| i.instance_id != instance_id);
        self.settings.set_configured_service_instances(&list);
        self.settings.remove_instance_settings(instance_id);
        if self.settings.current_service_id() == instance_id
            && let Some(first) = list.first()
        {
            self.settings.set_current_service_id(&first.instance_id);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn fetch_models_for_instance(self: &Arc<Self>, instance_id: String, service_id: String) {
        let this = self.clone();
        self.runtime.spawn(async move {
            let svc = service_by_id(&service_id);
            let creds = ServiceCredentials {
                api_key: this.settings.instance_api_key(&instance_id),
                base_url: this.settings.instance_base_url(&instance_id),
                model_id: this.settings.instance_effective_model_id(&instance_id),
                ..Default::default()
            };
            let client = reqwest::Client::new();
            match fetch_models(&client, &svc, &creds).await {
                Ok(models) => {
                    this.fetched_models_cache
                        .write()
                        .expect("cache")
                        .insert(instance_id, models);
                    let _ = this.ui_tx.send(UiNotification::StatusMessage(
                        "Fetched models successfully".into(),
                    ));
                }
                Err(e) => {
                    let _ = this
                        .ui_tx
                        .send(UiNotification::StatusMessage(format!("Model fetch failed: {e}")));
                }
            }
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }

    pub fn sync_mcp_servers(self: &Arc<Self>) {
        let this = self.clone();
        self.runtime.spawn(async move {
            this.mcp_manager.sync_all(&this.registry).await;
            let st = this.mcp_manager.status_snapshot().await;
            *this.mcp_statuses.write().expect("mcp status") = st;
            let _ = this.ui_tx.send(UiNotification::Refresh);
        });
    }

    pub fn popular_mcp_list(&self) -> Vec<PopularMcpServer> {
        popular_mcp_servers()
    }

    pub fn all_provider_defs(&self) -> Vec<ServiceDef> {
        all_services()
    }

    pub fn add_mcp_server(&self, cfg: McpServerConfig, sync_after: Arc<Self>) {
        let mut servers = self.settings.mcp_servers();
        servers.push(cfg);
        self.settings.set_mcp_servers(&servers);
        sync_after.sync_mcp_servers();
    }

    pub fn remove_mcp_server(&self, id: &str, sync_after: Arc<Self>) {
        let mut servers = self.settings.mcp_servers();
        servers.retain(|s| s.id != id);
        self.settings.set_mcp_servers(&servers);
        sync_after.sync_mcp_servers();
    }

    pub fn import_claude_mcp(&self, sync_after: Arc<Self>) -> usize {
        let imp = import_claude_desktop_config(None);
        if imp.servers.is_empty() {
            return 0;
        }
        let mut existing = self.settings.mcp_servers();
        let added = imp.servers.len();
        existing.extend(imp.servers);
        self.settings.set_mcp_servers(&existing);
        sync_after.sync_mcp_servers();
        added
    }

    pub fn add_shared_folder(&self, path: String) {
        let mut list = self.settings.shared_folders();
        if !list.iter().any(|f| f.path.eq_ignore_ascii_case(&path)) {
            list.push(SharedFolderConfig {
                path,
                read_only: false,
            });
            self.settings.set_shared_folders(&list);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn remove_shared_folder(&self, idx: usize) {
        let mut list = self.settings.shared_folders();
        if idx < list.len() {
            list.remove(idx);
            self.settings.set_shared_folders(&list);
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn is_auto_start_enabled(&self) -> bool {
        is_start_with_windows()
    }

    pub fn toggle_auto_start(&self, enabled: bool) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        set_start_with_windows(enabled, &exe)?;
        self.settings.set_daemon_enabled(enabled);
        let _ = self.ui_tx.send(UiNotification::Refresh);
        Ok(())
    }

    pub fn shutdown(&self) {
        self.flush_pending_geometry();
        let _ = self.shutdown_tx.send(true);
        if let Some(srv) = &self.debug_server {
            srv.shutdown();
        }
    }
}

struct ControllerDebugBridge {
    target: Arc<RwLock<Option<std::sync::Weak<AppController>>>>,
}

impl ControllerDebugBridge {
    fn with_ctrl<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&Arc<AppController>) -> R,
    {
        let weak = self.target.read().ok()?.clone()?;
        let arc = weak.upgrade()?;
        Some(f(&arc))
    }
}

impl DebugBridge for ControllerDebugBridge {
    fn snapshot_state(&self) -> Value {
        self.with_ctrl(|c| {
            let (pname, model) = c.active_provider_label();
            json!({
                "ok": true,
                "activeRoute": c.active_route.read().expect("r").as_str(),
                "currentConversationId": *c.current_conversation_id.read().expect("cid"),
                "isTurnRunning": c.is_streaming.load(Ordering::SeqCst),
                "chatHistoryCount": c.chat_messages.read().expect("m").len(),
                "savedConversationsCount": c.saved_conversations.read().expect("sc").len(),
                "activeService": pname,
                "activeModel": model,
                "themeMode": c.settings.theme_mode().as_name(),
                "canvasBackground": c.settings.canvas_background().as_name(),
                "availableToolsCount": c.registry.builtin_ids().len(),
            })
        })
        .unwrap_or_else(|| json!({ "ok": false }))
    }

    fn active_route(&self) -> String {
        self.with_ctrl(|c| c.active_route.read().expect("r").as_str().to_string())
            .unwrap_or_else(|| "chat".into())
    }

    fn navigate(&self, route: &str) -> Result<(), String> {
        let parsed = AppRoute::from_str(route)
            .ok_or_else(|| format!("Unknown route: '{route}' (expected chat|activity|settings)"))?;
        self.with_ctrl(|c| {
            *c.active_route.write().expect("r") = parsed;
            let _ = c.ui_tx.send(UiNotification::Navigate(parsed));
        });
        Ok(())
    }

    fn set_theme(&self, theme_name: &str) -> Result<(), String> {
        let mode = ThemeMode::from_name(theme_name);
        if mode.as_name() != theme_name.trim() {
            return Err(format!("Unknown theme: '{theme_name}'"));
        }
        self.with_ctrl(|c| {
            c.settings.set_theme_mode(mode);
            let _ = c.ui_tx.send(UiNotification::ThemeChanged);
        });
        Ok(())
    }

    fn list_conversations(&self) -> Value {
        self.with_ctrl(|c| {
            let list: Vec<Value> = c
                .saved_conversations
                .read()
                .expect("sc")
                .iter()
                .map(|conv| {
                    json!({
                        "id": conv.id,
                        "title": conv.title,
                        "messageCount": conv.messages.len(),
                        "updatedAt": conv.updated_at,
                    })
                })
                .collect();
            Value::Array(list)
        })
        .unwrap_or_else(|| json!([]))
    }

    fn invoke_tool(&self, name: &str, args: Value) -> Value {
        self.with_ctrl(|c| {
            let reg = c.registry.clone();
            let tool_name = name.to_string();
            let out = c
                .runtime
                .block_on(async move { reg.invoke_by_name(&tool_name, args).await });
            json!({
                "ok": out.succeeded,
                "tool": out.tool_name,
                "durationMs": out.duration_ms,
                "content": out.content,
            })
        })
        .unwrap_or_else(|| json!({ "ok": false, "error": "Controller unavailable" }))
    }

    fn request_quit(&self) {
        let _ = self.with_ctrl(|c| {
            let _ = c.ui_tx.send(UiNotification::Quit);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geom(x: f32, y: f32, w: f32, h: f32) -> WindowGeometry {
        WindowGeometry {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn geometry_debouncer_coalesces_rapid_resizes_and_flushes_latest() {
        let mut deb = GeometryDebouncer::default();
        let initial = geom(100.0, 100.0, 1000.0, 700.0);
        deb.seed_saved(initial);

        // Identical geometry does not schedule a save
        assert_eq!(deb.record(initial), None);

        // Rapid resize burst supersedes earlier revisions
        let r1 = deb.record(geom(100.0, 100.0, 1050.0, 700.0)).expect("rev 1");
        let r2 = deb.record(geom(100.0, 100.0, 1100.0, 720.0)).expect("rev 2");
        assert_ne!(r1, r2);
        // Duplicate of pending geometry is ignored
        assert_eq!(deb.record(geom(100.0, 100.0, 1100.0, 720.0)), None);

        // Stale timer revision is a no-op
        assert_eq!(deb.take_if_revision(r1), None);
        // Matching timer revision commits and clears pending
        assert_eq!(deb.take_if_revision(r2), Some(geom(100.0, 100.0, 1100.0, 720.0)));
        assert_eq!(deb.take_if_revision(r2), None);
        assert_eq!(deb.flush(), None);

        // Resizing then flushing on shutdown persists the latest geometry immediately
        let r3 = deb.record(geom(50.0, 60.0, 1280.0, 800.0)).expect("rev 3");
        assert_eq!(deb.flush(), Some(geom(50.0, 60.0, 1280.0, 800.0)));
        // Late timer after shutdown flush is a no-op
        assert_eq!(deb.take_if_revision(r3), None);
    }

    #[test]
    fn stream_refresh_throttler_coalesces_bursts_at_target_cadence() {
        let interval = Duration::from_millis(25);
        let mut t = StreamRefreshThrottler::new(interval);
        let t0 = Instant::now();

        // First delta flushes immediately for zero TTFT latency
        assert!(t.on_delta(t0));
        assert_eq!(t.next_flush_delay(t0), None);

        // Rapid deltas within the window coalesce into one pending flush
        assert!(!t.on_delta(t0 + Duration::from_millis(2)));
        assert!(!t.on_delta(t0 + Duration::from_millis(5)));
        assert!(!t.on_delta(t0 + Duration::from_millis(10)));
        assert_eq!(
            t.next_flush_delay(t0 + Duration::from_millis(10)),
            Some(Duration::from_millis(15))
        );

        // Timer firing flushes once and clears pending
        assert!(t.take_pending(t0 + Duration::from_millis(25)));
        assert!(!t.take_pending(t0 + Duration::from_millis(26)));

        // Non-delta immediate transition resets pending state
        assert!(!t.on_delta(t0 + Duration::from_millis(30)));
        t.mark_sent(t0 + Duration::from_millis(32));
        assert!(!t.take_pending(t0 + Duration::from_millis(40)));
    }

    fn sample_msg(role: ChatRole, text: &str) -> ChatMessage {
        ChatMessage {
            id: Uuid::new_v4().to_string(),
            role,
            parts: vec![MessagePart::Text(text.to_string())],
            attachments: Vec::new(),
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 1_700_000_000_000,
            stat: None,
            created_files: Vec::new(),
        }
    }

    #[test]
    fn message_version_store_cycles_versions_and_truncates_cleanly() {
        let mut store = MessageVersionStore::default();
        let v1 = sample_msg(ChatRole::Assistant, "First answer");
        let v2 = sample_msg(ChatRole::Assistant, "Second answer");
        let v3 = sample_msg(ChatRole::Assistant, "Third answer");

        store.record_existing("conv-1", 1, v1);
        assert_eq!(store.info("conv-1", 1), None); // single version hides switcher

        store.push_new_version("conv-1", 1, v2);
        assert_eq!(store.info("conv-1", 1), Some((2, 2)));

        store.push_new_version("conv-1", 1, v3);
        assert_eq!(store.info("conv-1", 1), Some((3, 3)));

        let switched = store.switch("conv-1", 1, -1).expect("prev");
        assert_eq!(switched.text(), "Second answer");
        assert_eq!(store.info("conv-1", 1), Some((2, 3)));

        let wrapped = store.switch("conv-1", 1, 2).expect("wrap");
        assert_eq!(wrapped.text(), "First answer");
        assert_eq!(store.info("conv-1", 1), Some((1, 3)));

        store.truncate_from("conv-1", 1);
        assert_eq!(store.info("conv-1", 1), None);
    }

    #[test]
    fn build_branched_conversation_clones_prefix_with_fresh_ids() {
        let msgs = vec![
            sample_msg(ChatRole::User, "Hello"),
            sample_msg(ChatRole::Assistant, "Hi there"),
            sample_msg(ChatRole::User, "Later turn"),
        ];
        let branched =
            build_branched_conversation("Project Plan", &msgs, 1).expect("should branch");
        assert_eq!(branched.title, "Project Plan (Branch)");
        assert_eq!(branched.messages.len(), 2);
        assert_ne!(branched.messages[0].id, msgs[0].id);
        assert_ne!(branched.messages[1].id, msgs[1].id);
        assert_eq!(branched.messages[0].to_chat_message().text(), "Hello");
        assert_eq!(branched.messages[1].to_chat_message().text(), "Hi there");

        assert!(build_branched_conversation("Project Plan", &msgs, 99).is_none());
    }
}
