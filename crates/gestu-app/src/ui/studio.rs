//! Interactive Studio — Adaptive dashboards, interactive tools, roleplay & saved live apps.
//!
//! Ports Android's `InteractiveModeDashboard.kt`, `InteractiveTemplates.kt`,
//! `PromptCustomizerSheet.kt`, `StoryLength.kt`, and `SavedAppsStorage.kt` into a split desktop
//! workspace with a live `gestu-ui` Preview & Runner pane.

use crate::turn_runtime::{lock_recover, write_recover};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Local};
use gestu_storage::saved_apps::{SavedAppsStore, SavedInteractiveApp};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AppContext as _, ClipboardItem, Entity, Focusable as _, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::{AppController, AppRoute, UiNotification};
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla, hairline};
use crate::ui::dynamic_ui::{
    DynamicUiStore, UiCallbackFn, parse_gestu_ui, render_gestu_ui_preview,
};
use crate::ui::tokens::{
    GestuRadius, GestuSemantics, GestuSpacing, card_plate, page_header, pro_glow_card_plate,
    row_icon_tile,
};

// ---------------------------------------------------------------------------
// Controller Bridge & Save-to-Studio API (used by markdown.rs & dynamic_ui.rs)
// ---------------------------------------------------------------------------

static APP_CTRL: OnceLock<Arc<AppController>> = OnceLock::new();
static PENDING_SAVED_APPS: OnceLock<Mutex<Vec<SavedInteractiveApp>>> = OnceLock::new();

fn pending_saved_apps() -> &'static Mutex<Vec<SavedInteractiveApp>> {
    PENDING_SAVED_APPS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Registers the active `AppController` and flushes any apps saved from chat cards before
/// Studio/Today/Stats was first visited.
pub fn register_controller(ctrl: Arc<AppController>) {
    let _ = APP_CTRL.set(Arc::clone(&ctrl));
    flush_pending_saved_apps(&ctrl);
}

fn flush_pending_saved_apps(ctrl: &Arc<AppController>) {
    let queued: Vec<SavedInteractiveApp> = {
        let mut guard = lock_recover(&pending_saved_apps());
        std::mem::take(&mut *guard)
    };
    if queued.is_empty() {
        return;
    }
    let store = SavedAppsStore::new(ctrl.settings.clone());
    for app in queued {
        store.save_or_update(app);
    }
}

/// Persists a `gestu-ui` JSON card into `SavedAppsStore` and emits a status toast.
pub fn save_gestu_ui_to_studio(title: &str, category: &str, description: &str, node_json: &str) {
    let clean_title = if title.trim().is_empty() {
        "Interactive Card"
    } else {
        title.trim()
    };
    let app = SavedInteractiveApp {
        id: String::new(),
        title: clean_title.to_string(),
        category: category.to_string(),
        description: description.to_string(),
        node_json: node_json.to_string(),
        widget_html: None,
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    persist_or_queue_saved_app(app);
}

/// Persists a `gestu-widget` HTML app into `SavedAppsStore` and emits a status toast.
pub fn save_live_widget_to_studio(title: &str, widget_html: &str) {
    let clean_title = if title.trim().is_empty() {
        "Live Widget"
    } else {
        title.trim()
    };
    let app = SavedInteractiveApp {
        id: String::new(),
        title: clean_title.to_string(),
        category: "Live Widget".to_string(),
        description: "Sandboxed offline HTML mini-app".to_string(),
        node_json: String::new(),
        widget_html: Some(widget_html.to_string()),
        created_at_ms: 0,
        updated_at_ms: 0,
    };
    persist_or_queue_saved_app(app);
}

fn persist_or_queue_saved_app(app: SavedInteractiveApp) {
    let title = app.title.clone();
    if let Some(ctrl) = APP_CTRL.get() {
        let store = SavedAppsStore::new(ctrl.settings.clone());
        store.save_or_update(app);
        let _ = ctrl.ui_tx.send(UiNotification::StatusMessage(format!(
            "Saved \"{title}\" to Interactive Studio"
        )));
    } else {
        lock_recover(&pending_saved_apps()).push(app);
    }
}

// ---------------------------------------------------------------------------
// Catalog Types (InteractiveTemplates.kt + StoryLength.kt)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StudioMode {
    DashboardsAndTools,
    RoleplayAndStories,
    SavedLibrary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateCategory {
    All,
    Dashboards,
    Calculators,
    Quizzes,
    Tools,
    Stories,
}

impl TemplateCategory {
    pub const DASHBOARD_FILTERS: &'static [Self] = &[
        Self::All,
        Self::Dashboards,
        Self::Calculators,
        Self::Quizzes,
        Self::Tools,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Dashboards => "Dashboards",
            Self::Calculators => "Calculators",
            Self::Quizzes => "Quizzes",
            Self::Tools => "Tools",
            Self::Stories => "Stories & RPGs",
        }
    }

    pub const fn icon(self) -> IconName {
        match self {
            Self::All => IconName::Star,
            Self::Dashboards => IconName::LayoutDashboard,
            Self::Calculators => IconName::Gauge,
            Self::Quizzes => IconName::CircleCheck,
            Self::Tools => IconName::Wrench,
            Self::Stories => IconName::BookOpen,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StoryLength {
    Short,
    #[default]
    Standard,
    Long,
}

impl StoryLength {
    pub const ALL: &'static [Self] = &[Self::Short, Self::Standard, Self::Long];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Short => "Short",
            Self::Standard => "Standard",
            Self::Long => "Long",
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Standard => "standard",
            Self::Long => "long",
        }
    }

    pub const fn direction(self) -> &'static str {
        match self {
            Self::Short => {
                "Keep every scene short and propulsive: two or three tight paragraphs of action and one line of dialogue at most, then the decision. Never summarise the choice away — the reader still sees the consequence of what they picked last turn, in a single sentence."
            }
            Self::Standard => {
                "Write each scene as four to six paragraphs: open by showing what the reader's last choice caused, then place them in the room with sensory detail, give at least one character a line of dialogue in their own voice, and end on the decision with the stakes already felt rather than explained."
            }
            Self::Long => {
                "Write each scene richly, eight to twelve paragraphs: begin with the consequence of the reader's last choice, then build the place with concrete sensory detail (temperature, sound, smell, light), let characters speak in distinct voices and interrupt each other, give the reader an interior moment where their character notices something only they would notice, raise the pressure twice before the decision, and close on the choice with the cost of each option visible in the prose."
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CustomizationTag {
    pub group: &'static str,
    pub options: &'static [&'static str],
}

#[derive(Debug, Clone, Copy)]
pub struct InteractiveTemplate {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub category: TemplateCategory,
    pub badge: &'static str,
    pub icon: IconName,
    pub prompt: &'static str,
    pub customization_tags: &'static [CustomizationTag],
    pub offline_demo_json: &'static str,
}

pub const ROLEPLAY_SEEDS: &[&str] = &[
    "Cyberpunk detective in Neo-Tokyo",
    "Alpine blizzard survival",
    "Space station AI mystery",
    "Medieval tavern intrigue",
];

pub const REACTIVE_PLAYGROUND_DEMO_JSON: &str = r#"{
  "type": "card",
  "title": "Reactive Budget Sandbox",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Zero-Latency Local Calc", "color": "primary"},
      {"type": "badge", "value": "Offline Ready", "color": "secondary"}
    ]},
    {"type": "text", "value": "Adjust your monthly target and click Recalculate — values compute locally in milliseconds without calling an LLM.", "style": "caption"},
    {"type": "grid", "columns": 2, "children": [
      {"type": "stat", "id": "daily_allow", "label": "Daily Spend (70%)", "value": "81.67", "description": "USD / day (30d)"},
      {"type": "stat", "id": "monthly_save", "label": "Monthly Savings (30%)", "value": "1050", "description": "USD / month"}
    ]},
    {"type": "text_input", "id": "budget", "label": "Monthly Target ($)", "value": "3500"},
    {"type": "row", "children": [
      {"type": "button", "label": "Compute Daily", "variant": "filled", "action": {"type": "local_calc", "targetId": "daily_allow", "formula": "round(budget * 0.70 / 30)"}},
      {"type": "button", "label": "Compute Savings", "variant": "tonal", "action": {"type": "local_calc", "targetId": "monthly_save", "formula": "round(budget * 0.30)"}}
    ]}
  ]
}"#;

pub const STUDIO_TEMPLATES: &[InteractiveTemplate] = &[
    // --- Dashboards (5) ---
    InteractiveTemplate {
        id: "daily_command_center",
        title: "Daily Command Center & Briefing",
        description: "Executive hub for calendar, tasks, memories, and device status.",
        category: TemplateCategory::Dashboards,
        badge: "Connected",
        icon: IconName::CalendarDays,
        prompt: "Build a connected Daily Command Center dashboard tied into my real assistant state. Use get_local_time, list_tasks, and stored memories to show today's schedule, active priorities, and interactive controls that let me schedule tasks or save notes to memory.",
        customization_tags: &[
            CustomizationTag {
                group: "Briefing Mode",
                options: &[
                    "Morning Executive Briefing",
                    "Midday Focus Triage",
                    "Evening Wrap-Up & Tomorrow Prep",
                ],
            },
            CustomizationTag {
                group: "Connected Sources",
                options: &[
                    "Calendar, Tasks & Memory",
                    "Scheduled Tasks & Commitments",
                    "Inbox & Focus Priorities",
                ],
            },
            CustomizationTag {
                group: "Action Style",
                options: &[
                    "One-Tap Timeblocking",
                    "Eisenhower Priority Matrix",
                    "Deep-Work Pomodoro Planner",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "column",
  "children": [
    {"type": "card", "title": "Daily Command Center", "children": [
      {"type": "row", "children": [
        {"type": "badge", "value": "Live Connected", "color": "primary"},
        {"type": "badge", "value": "On Track", "color": "success"}
      ]},
      {"type": "grid", "columns": 3, "children": [
        {"type": "stat", "value": "3", "label": "Commitments", "description": "Next in 45m"},
        {"type": "stat", "value": "2", "label": "Automations", "description": "Active tasks"},
        {"type": "stat", "value": "86%", "label": "Focus Score", "description": "Deep work"}
      ]},
      {"type": "table", "headers": ["Time", "Commitment", "Source"], "rows": [
        ["10:00 AM", "Product Architecture Review", "Calendar"],
        ["1:30 PM", "Deep Work: Interactive Studio", "Focus Block"],
        ["6:00 PM", "Evening Digest Automation", "Scheduled Task"]
      ]}
    ]},
    {"type": "card", "title": "Priority Triage & Actions", "children": [
      {"type": "checkbox", "id": "focus_1", "label": "Review unread priority notifications", "checked": true},
      {"type": "checkbox", "id": "focus_2", "label": "Lock 90-minute afternoon focus block", "checked": true},
      {"type": "checkbox", "id": "focus_3", "label": "Save today's key decisions to Memory Store", "checked": false},
      {"type": "text_input", "id": "quick_reminder", "label": "Quick Task or Memory Note", "placeholder": "e.g. Remind me at 5 PM to send release notes"},
      {"type": "choice", "id": "command_action", "label": "Execute Connected Action", "confirmLabel": "Run Command Action", "action": {"type": "callback", "event": "run_daily_command", "collectFrom": ["focus_1", "focus_2", "focus_3", "quick_reminder", "command_action"]}, "options": [
        {"label": "Refresh Live Tasks & Memory State", "value": "refresh_all"},
        {"label": "Schedule Focus Block & Save Priorities", "value": "commit_schedule"},
        {"label": "Create Reminder from Quick Note", "value": "schedule_note"}
      ]}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "automation_control_hub",
        title: "Automation & Scheduled Tasks Hub",
        description: "Inspect and manage recurring tasks and cron routines.",
        category: TemplateCategory::Dashboards,
        badge: "Automations",
        icon: IconName::Activity,
        prompt: "Build an interactive Automation & Scheduled Tasks Hub connected to my assistant tools. Call list_tasks to inspect active scheduled tasks, display their cadence and status, and provide an interactive builder to schedule new recurring or one-shot tasks.",
        customization_tags: &[
            CustomizationTag {
                group: "Automation Focus",
                options: &[
                    "Daily Briefings & Digest Tasks",
                    "Proactive Inbox & Calendar Monitors",
                    "Custom Cron & Reminder Workflows",
                ],
            },
            CustomizationTag {
                group: "Default Cadence",
                options: &[
                    "Every Morning (8:00 AM)",
                    "Twice Daily (9 AM & 6 PM)",
                    "Hourly Heartbeat Check",
                    "Weekly Review",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "column",
  "children": [
    {"type": "card", "title": "Scheduled Automations", "children": [
      {"type": "row", "children": [
        {"type": "badge", "value": "Scheduler Ready", "color": "primary"}
      ]},
      {"type": "grid", "columns": 2, "children": [
        {"type": "stat", "value": "2 Active", "label": "Recurring Tasks", "description": "Next at 8:00 AM"},
        {"type": "stat", "value": "100%", "label": "Last Run Status", "description": "Zero failures"}
      ]},
      {"type": "table", "headers": ["Schedule", "Task Prompt", "Status"], "rows": [
        ["0 8 * * *", "Morning briefing & calendar triage", "Active"],
        ["0 18 * * 1-5", "End-of-day memory & task wrap-up", "Active"]
      ]}
    ]},
    {"type": "card", "title": "Create Automation", "children": [
      {"type": "text_input", "id": "new_task_prompt", "label": "Automation Instruction", "value": "Summarize unread priority emails and today's commitments"},
      {"type": "slider", "id": "task_hour", "label": "Run Hour (24h Clock)", "value": 8, "min": 0, "max": 23, "step": 1},
      {"type": "choice", "id": "task_cadence", "label": "Select Cadence", "confirmLabel": "Schedule Automation", "action": {"type": "callback", "event": "create_automation", "collectFrom": ["new_task_prompt", "task_hour", "task_cadence"]}, "options": [
        {"label": "Schedule Daily Recurring Task", "value": "daily"},
        {"label": "Schedule Weekday Routine (Mon–Fri)", "value": "weekdays"},
        {"label": "Refresh Active Task List", "value": "refresh_tasks"}
      ]}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "memory_knowledge_hub",
        title: "Second Brain & Memory Hub",
        description: "Browse, capture, and organize persistent memories.",
        category: TemplateCategory::Dashboards,
        badge: "Second Brain",
        icon: IconName::Brain,
        prompt: "Create a connected Second Brain & Memory Hub dashboard tied into my assistant's MemoryStore. Display my stored memories organized by category (Preferences, Projects, Learnings, General), and provide interactive controls to store, reinforce, or prune facts.",
        customization_tags: &[
            CustomizationTag {
                group: "Memory View",
                options: &[
                    "All Categories",
                    "Active Projects & Goals",
                    "Personal Preferences & Rules",
                    "Technical Notes & Snippets",
                ],
            },
            CustomizationTag {
                group: "Curation Action",
                options: &[
                    "Browse, Add & Reinforce Memories",
                    "Deduplicate & Prune Stale Facts",
                    "Capture New Project Brief",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "column",
  "children": [
    {"type": "card", "title": "Second Brain Memory Store", "children": [
      {"type": "grid", "columns": 3, "children": [
        {"type": "stat", "value": "18", "label": "Memories", "description": "Encrypted local"},
        {"type": "stat", "value": "6", "label": "Reinforced", "description": "High-utility"},
        {"type": "stat", "value": "4", "label": "Categories", "description": "Indexed"}
      ]},
      {"type": "table", "headers": ["Key", "Category", "Summary"], "rows": [
        ["coding_style", "Preference", "Rust + GPUI, strict design tokens"],
        ["current_focus", "General", "Expanding Interactive Studio & Today"],
        ["morning_routine", "Learning", "Prefers concise schedule tables at 8 AM"]
      ]}
    ]},
    {"type": "card", "title": "Store or Reinforce Memory", "children": [
      {"type": "text_input", "id": "mem_key", "label": "Memory Key", "placeholder": "e.g. project_milestone"},
      {"type": "text_input", "id": "mem_val", "label": "Fact, Preference, or Learning", "placeholder": "e.g. Ship Interactive Studio v2 this week"},
      {"type": "choice", "id": "mem_category", "label": "Memory Operation", "confirmLabel": "Commit to Memory Store", "action": {"type": "callback", "event": "update_memory_hub", "collectFrom": ["mem_key", "mem_val", "mem_category"]}, "options": [
        {"label": "Store as New Persistent Memory", "value": "store"},
        {"label": "Record as Categorized Learning", "value": "learn"},
        {"label": "Reinforce High-Value Memory", "value": "reinforce"}
      ]}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "budget_tracker",
        title: "Personal Budget & Expense Hub",
        description: "Spending gauges, weekly trends, and memory-synced expenses.",
        category: TemplateCategory::Dashboards,
        badge: "Popular",
        icon: IconName::LayoutDashboard,
        prompt: "Build a connected personal expense tracker with monthly budget stats, a spending chart, an add-expense form with category choices, and summary metrics. Persist logged expenses and budget targets across sessions using memory_store.",
        customization_tags: &[
            CustomizationTag {
                group: "Timeframe",
                options: &["Monthly", "Weekly", "Bi-Weekly Paycheck", "Yearly"],
            },
            CustomizationTag {
                group: "Currency",
                options: &["USD ($)", "CAD ($)", "EUR (€)", "GBP (£)", "JPY (¥)"],
            },
            CustomizationTag {
                group: "Focus",
                options: &[
                    "Personal Spending",
                    "Small Business",
                    "Household & Shared Bills",
                    "Travel Budget",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "column",
  "children": [
    {"type": "card", "title": "This Month's Budget", "children": [
      {"type": "row", "children": [{"type": "badge", "value": "On Track", "color": "primary"}]},
      {"type": "grid", "columns": 2, "children": [
        {"type": "stat", "value": "$2,450", "label": "Total Spent", "description": "of $3,200 limit"},
        {"type": "stat", "value": "$750", "label": "Remaining", "description": "23% budget left"}
      ]},
      {"type": "progress", "value": 0.77, "label": "Monthly Limit Usage"}
    ]},
    {"type": "chart", "title": "Daily Spending (This Week)", "labels": ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"], "values": [180, 260, 95, 580, 240, 900, 195], "color": "primary"},
    {"type": "card", "title": "Quick Expense Entry", "children": [
      {"type": "text_input", "id": "exp_desc", "label": "Description", "placeholder": "e.g. Groceries"},
      {"type": "text_input", "id": "exp_amount", "label": "Amount ($)", "placeholder": "0.00"},
      {"type": "choice", "id": "exp_category", "label": "Category", "confirmLabel": "Add Transaction", "action": {"type": "callback", "event": "add_expense", "collectFrom": ["exp_desc", "exp_amount", "exp_category"]}, "options": [
        {"label": "Food", "value": "food"},
        {"label": "Transport", "value": "transport"},
        {"label": "Utilities", "value": "utilities"},
        {"label": "Leisure", "value": "leisure"}
      ]}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "habit_tracker",
        title: "Daily Habit & Routine Streak",
        description: "Habit streaks, daily checklists, and weekly goal meters.",
        category: TemplateCategory::Dashboards,
        badge: "Productivity",
        icon: IconName::Flame,
        prompt: "Create a connected daily habit and routine tracker with streak stats, checkboxes for hydration/reading/workout habits, a progress meter, and motivational notes. Persist completed habit streaks using memory_store.",
        customization_tags: &[
            CustomizationTag {
                group: "Focus",
                options: &[
                    "Health & Fitness",
                    "Work & Study",
                    "Mindfulness",
                    "Creative & Coding Streak",
                ],
            },
            CustomizationTag {
                group: "Goal Type",
                options: &["Daily Streak", "Weekly Target", "30-Day Challenge Sprint"],
            },
        ],
        offline_demo_json: r#"{
  "type": "column",
  "children": [
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "14", "label": "Day Streak", "description": "Current run"},
      {"type": "stat", "value": "85%", "label": "Consistency", "description": "Last 30 days"},
      {"type": "stat", "value": "3/4", "label": "Today", "description": "Completed"}
    ]},
    {"type": "card", "title": "Today's Core Habits", "children": [
      {"type": "checkbox", "id": "h1", "label": "Drink 2.5L of Water", "checked": true},
      {"type": "checkbox", "id": "h2", "label": "30-min Morning Workout", "checked": true},
      {"type": "checkbox", "id": "h3", "label": "Read 20 Pages of a Book", "checked": true},
      {"type": "checkbox", "id": "h4", "label": "Meditate & Unwind (10 min)", "checked": false},
      {"type": "progress", "value": 0.75, "label": "Daily Completion"},
      {"type": "progress", "value": 0.50, "label": "Weekly Goal: 3 of 6 workouts"}
    ]},
    {"type": "quote", "text": "We are what we repeatedly do. Excellence, then, is not an act, but a habit.", "source": "Will Durant"},
    {"type": "button", "label": "Log Completed Habits", "variant": "filled", "action": {"type": "callback", "event": "log_habits", "collectFrom": ["h1", "h2", "h3", "h4"]}}
  ]
}"#,
    },
    // --- Calculators (2) ---
    InteractiveTemplate {
        id: "mortgage_calc",
        title: "Mortgage & Loan Calculator",
        description: "Principal and interest sliders with instant payment math.",
        category: TemplateCategory::Calculators,
        badge: "Finance",
        icon: IconName::Gauge,
        prompt: "Create an interactive loan and mortgage payment calculator with sliders for loan amount, interest rate, and term in years, showing monthly payment stats and loan cost breakdown.",
        customization_tags: &[
            CustomizationTag {
                group: "Loan Type",
                options: &[
                    "Fixed Rate",
                    "Adjustable Rate",
                    "Auto Loan",
                    "Investment Property",
                ],
            },
            CustomizationTag {
                group: "Term",
                options: &["30 Years", "15 Years", "10 Years", "5 Years"],
            },
            CustomizationTag {
                group: "Extra Costs",
                options: &[
                    "Principal & Interest Only",
                    "Include Property Tax & Insurance",
                    "Include Monthly Extra Prepayment",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Loan Payment Estimator",
  "children": [
    {"type": "grid", "columns": 2, "children": [
      {"type": "stat", "id": "monthly_est", "value": "2212", "label": "Est. Monthly ($)", "description": "Principal & Interest"},
      {"type": "stat", "id": "interest_yr", "value": "22750", "label": "Year-1 Interest ($)", "description": "Annual interest"}
    ]},
    {"type": "divider"},
    {"type": "slider", "id": "loan_principal", "label": "Loan Amount ($)", "value": 350000, "min": 50000, "max": 1000000, "step": 25000},
    {"type": "slider", "id": "loan_rate", "label": "Interest Rate (%)", "value": 6.5, "min": 2.0, "max": 12.0, "step": 0.25},
    {"type": "slider", "id": "loan_term", "label": "Loan Term (Years)", "value": 30, "min": 5, "max": 30, "step": 5},
    {"type": "row", "children": [
      {"type": "button", "label": "Estimate Interest", "variant": "tonal", "action": {"type": "local_calc", "targetId": "interest_yr", "formula": "round(loan_principal * loan_rate / 100)"}},
      {"type": "button", "label": "Send Breakdown to Chat", "variant": "filled", "action": {"type": "callback", "event": "calculate_loan", "collectFrom": ["loan_principal", "loan_rate", "loan_term"]}}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "bill_split",
        title: "Split Bill & Tip Calculator",
        description: "Split bills fast with tip chips and per-person totals.",
        category: TemplateCategory::Calculators,
        badge: "Utility",
        icon: IconName::Zap,
        prompt: "Build an interactive bill splitting and tip calculator with bill amount input, tip percentage chips (15%, 18%, 20%, 25%), number of people slider, and per-person total stats.",
        customization_tags: &[
            CustomizationTag {
                group: "Tip Presets",
                options: &["15%, 18%, 20%", "10%, 15%, 20%", "18%, 20%, 25%"],
            },
            CustomizationTag {
                group: "Splitting",
                options: &[
                    "Equal Split",
                    "Itemized by Seat",
                    "Shared Appetizers + Entrees",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Bill & Tip Splitter",
  "children": [
    {"type": "text_input", "id": "bill_amt", "label": "Total Bill Amount ($)", "value": "120"},
    {"type": "slider", "id": "tip_pct", "label": "Tip (%)", "value": 20, "min": 10, "max": 30, "step": 1},
    {"type": "slider", "id": "party_size", "label": "People in Party", "value": 4, "min": 1, "max": 10, "step": 1},
    {"type": "divider"},
    {"type": "grid", "columns": 2, "children": [
      {"type": "stat", "id": "tip_total", "value": "24", "label": "Total Tip ($)", "description": "Computed locally"},
      {"type": "stat", "id": "per_person", "value": "36", "label": "Per Person ($)", "description": "Bill + tip split"}
    ]},
    {"type": "row", "children": [
      {"type": "button", "label": "Recalc Per Person", "variant": "filled", "action": {"type": "local_calc", "targetId": "per_person", "formula": "(bill_amt * (1 + tip_pct / 100)) / party_size"}},
      {"type": "button", "label": "Recalc Tip", "variant": "tonal", "action": {"type": "local_calc", "targetId": "tip_total", "formula": "bill_amt * tip_pct / 100"}}
    ]}
  ]
}"#,
    },
    // --- Quizzes (2) ---
    InteractiveTemplate {
        id: "trivia_quiz",
        title: "World Trivia Challenge",
        description: "Multiple-choice rounds, live timer, and instant score.",
        category: TemplateCategory::Quizzes,
        badge: "Interactive",
        icon: IconName::CircleCheck,
        prompt: "Create an interactive world knowledge trivia game with question cards, countdown timer, answer options the player confirms, and instant scoring with explanation.",
        customization_tags: &[
            CustomizationTag {
                group: "Category",
                options: &[
                    "Geography",
                    "History",
                    "Science & Astronomy",
                    "Pop Culture & Cinema",
                    "Technology & AI",
                ],
            },
            CustomizationTag {
                group: "Difficulty",
                options: &["Casual", "Challenging", "Expert Olympiad"],
            },
            CustomizationTag {
                group: "Length",
                options: &["5 Questions", "10 Questions", "Endless Streak"],
            },
        ],
        offline_demo_json: r#"{
  "type": "column",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Question 1 of 5", "color": "primary"},
      {"type": "countdown", "seconds": 30, "label": "Time Left"}
    ]},
    {"type": "card", "title": "Which is the highest uninterrupted waterfall in the world?", "children": [
      {"type": "choice", "id": "quiz_q1", "label": "Choose your answer:", "confirmLabel": "Submit Answer", "action": {"type": "callback", "event": "submit_answer"}, "options": [
        {"label": "Niagara Falls (USA/Canada)", "value": "niagara"},
        {"label": "Angel Falls (Venezuela)", "value": "angel"},
        {"label": "Victoria Falls (Zambia/Zimbabwe)", "value": "victoria"},
        {"label": "Iguazu Falls (Argentina/Brazil)", "value": "iguazu"}
      ]},
      {"type": "button", "label": "Toggle Answer Explanation", "variant": "outlined", "action": {"type": "toggle", "targetId": "answer_reveal"}},
      {"type": "column", "id": "answer_reveal", "hidden": true, "children": [
        {"type": "alert", "title": "Angel Falls, Venezuela — 979 m (3,212 ft)", "message": "The world's highest uninterrupted waterfall, dropping off Auyán-tepui in Canaima National Park.", "severity": "info"}
      ]}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "vocab_drill",
        title: "Language Flashcard Drill",
        description: "Flashcard drills, reveals, and mastery progress.",
        category: TemplateCategory::Quizzes,
        badge: "Learning",
        icon: IconName::BookOpen,
        prompt: "Create an interactive language learning quiz app with vocabulary cards, options to reveal translation, answer selection, and a mastery progress bar.",
        customization_tags: &[
            CustomizationTag {
                group: "Language",
                options: &[
                    "French", "Spanish", "Japanese", "German", "Mandarin", "Italian",
                ],
            },
            CustomizationTag {
                group: "Level",
                options: &[
                    "Beginner A1",
                    "Intermediate B1",
                    "Advanced C1",
                    "Native Idioms",
                ],
            },
            CustomizationTag {
                group: "Topic Focus",
                options: &[
                    "Everyday Idioms & Wit",
                    "Travel & Dining",
                    "Business & Negotiation",
                    "Literature & Culture",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "column",
  "children": [
    {"type": "progress", "value": 0.6, "label": "Drill Progress: 6/10 Terms Mastered"},
    {"type": "card", "title": "« L'esprit de l'escalier »", "children": [
      {"type": "text", "value": "French Idiom", "style": "caption"},
      {"type": "divider"},
      {"type": "choice", "id": "drill_answer", "label": "What does it mean?", "confirmLabel": "Check Answer & Continue", "action": {"type": "callback", "event": "next_card"}, "options": [
        {"label": "Speaking before thinking it through", "value": "speak_first"},
        {"label": "Perfecting a reply after the moment has passed", "value": "staircase_wit"},
        {"label": "Repeating a phrase until it sticks", "value": "repeat"}
      ]},
      {"type": "button", "label": "Toggle Meaning", "variant": "tonal", "action": {"type": "toggle", "targetId": "meaning_reveal"}},
      {"type": "column", "id": "meaning_reveal", "hidden": true, "children": [
        {"type": "alert", "title": "Literal & Figurative Meaning", "message": "Thinking of the perfect witty retort only after the conversation has already ended (literally: 'staircase wit').", "severity": "info"}
      ]}
    ]}
  ]
}"#,
    },
    // --- Tools (2) ---
    InteractiveTemplate {
        id: "dev_workbench",
        title: "Developer Tools Scratchpad",
        description: "Regex tester and JSON formatter in copyable tabs.",
        category: TemplateCategory::Tools,
        badge: "Dev",
        icon: IconName::Code,
        prompt: "Create an interactive developer scratchpad with tabs for regex testing, text transforms, syntax-highlighted code output, and copy-to-clipboard buttons.",
        customization_tags: &[
            CustomizationTag {
                group: "Focus",
                options: &[
                    "RegEx & Strings",
                    "JSON & APIs",
                    "SQL Query Builder",
                    "DevOps & Shell",
                ],
            },
            CustomizationTag {
                group: "Target Runtime",
                options: &["Rust", "TypeScript / Node", "Python 3", "PowerShell"],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Developer Scratchpad",
  "children": [
    {"type": "tabs", "tabs": [
      {"label": "RegEx Matcher", "children": [
        {"type": "text_input", "id": "re_pattern", "label": "Regular Expression", "value": "^[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\\.[a-zA-Z]{2,}$"},
        {"type": "text_input", "id": "re_input", "label": "Test String", "value": "user@example.com"},
        {"type": "alert", "message": "Pattern matches user@example.com in full", "severity": "success"},
        {"type": "button", "label": "Evaluate Pattern", "action": {"type": "callback", "event": "eval_regex", "collectFrom": ["re_pattern", "re_input"]}}
      ]},
      {"label": "JSON Sample", "children": [
        {"type": "code", "language": "json", "code": "{\n  \"service\": \"Gestu-Desktop\",\n  \"status\": \"READY\",\n  \"latency_ms\": 18,\n  \"nodes\": 28\n}"},
        {"type": "button", "label": "Copy JSON Payload", "variant": "tonal", "action": {"type": "copy_to_clipboard", "text": "{\n  \"service\": \"Gestu-Desktop\",\n  \"status\": \"READY\",\n  \"latency_ms\": 18,\n  \"nodes\": 28\n}"}}
      ]}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "meeting_agenda",
        title: "Meeting Agenda & Timer",
        description: "Timed agenda with topic checklist and action table.",
        category: TemplateCategory::Tools,
        badge: "Meetings",
        icon: IconName::Terminal,
        prompt: "Build an interactive meeting agenda with a topic countdown timer, checkable agenda items, notes input, and an action item table with owners and status.",
        customization_tags: &[
            CustomizationTag {
                group: "Duration",
                options: &[
                    "15 Minutes (Standup)",
                    "30 Minutes (Sync)",
                    "45 Minutes (Planning)",
                    "60 Minutes (Deep Dive)",
                ],
            },
            CustomizationTag {
                group: "Template",
                options: &[
                    "Agile Standup",
                    "1-on-1 Review",
                    "Architecture Spec",
                    "Post-Mortem & Retro",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "column",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Daily Standup", "color": "primary"},
      {"type": "countdown", "seconds": 900, "label": "Time Remaining"}
    ]},
    {"type": "card", "title": "Agenda Topics", "children": [
      {"type": "checkbox", "id": "ag_1", "label": "1. Highlights & Wins (5 min)", "checked": true},
      {"type": "checkbox", "id": "ag_2", "label": "2. Bottlenecks & Regressions (5 min)", "checked": false},
      {"type": "checkbox", "id": "ag_3", "label": "3. Action Items for Next Sprint (5 min)", "checked": false}
    ]},
    {"type": "table", "headers": ["Owner", "Deliverable", "Status"], "rows": [
      ["Alex", "GPUI Render Pass", "Done"],
      ["Jordan", "Dynamic UI AST", "In Progress"],
      ["Taylor", "A11y Review", "Planned"]
    ]},
    {"type": "button", "label": "Send Summary to Chat", "variant": "filled", "action": {"type": "callback", "event": "export_agenda", "collectFrom": ["ag_1", "ag_2", "ag_3"]}}
  ]
}"#,
    },
    // --- Roleplay & Stories (9 ported from InteractiveTemplates.kt) ---
    InteractiveTemplate {
        id: "adventure_survival",
        title: "Wilderness Survival: Frozen Ridge",
        description: "Survive an alpine blizzard with rations, warmth, and dilemmas.",
        category: TemplateCategory::Stories,
        badge: "Epic Survival",
        icon: IconName::Compass,
        prompt: "Build an immersive choose-your-own-adventure wilderness survival game where I manage my health, body heat, and rations. Each turn presents rich narrative prose, an updated survival status HUD with stats and inventory chips, and 3 distinct action choices that determine whether I survive.",
        customization_tags: &[
            CustomizationTag {
                group: "Biome & Hazard",
                options: &[
                    "Sub-Zero Alpine Blizzard (-14°F)",
                    "Scorching Salt Flats (118°F)",
                    "Flooded Amazonian Canopy",
                    "Adrift Pacific Life Raft",
                    "Subterranean Glacial Cavern",
                ],
            },
            CustomizationTag {
                group: "Survivor Role",
                options: &[
                    "Bush Pilot & Navigator",
                    "Search & Rescue Paramedic",
                    "Backcountry Botanist",
                    "Retired Alpine Mountaineer",
                ],
            },
            CustomizationTag {
                group: "Companion",
                options: &[
                    "Solo Survivor",
                    "Injured Co-Pilot",
                    "Loyal Malamute Sled Dog",
                    "Stranded Geologist",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Chapter 1: The Crash Site",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Alpine Ridge", "color": "secondary"},
      {"type": "badge", "value": "Temp: -14°F", "color": "error"}
    ]},
    {"type": "text", "value": "Blizzard winds howl at 45 mph across the icy ridge. The wreckage of your bush plane lies smoking in a snowdrift. Your thermal parka is torn, and frostbite will set in within minutes unless you find or build shelter."},
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "82%", "label": "Health", "description": "Minor cuts"},
      {"type": "stat", "value": "41%", "label": "Body Heat", "description": "Shivering fast"},
      {"type": "stat", "value": "3", "label": "Rations", "description": "3 days supply"}
    ]},
    {"type": "chart", "title": "Hypothermia Risk (Past 4 Hours)", "labels": ["12:00", "13:00", "14:00", "15:00"], "values": [15, 35, 60, 85], "color": "error"},
    {"type": "chip_group", "id": "inventory", "selection": "multi", "chips": [
      {"label": "Survival Hatchet", "value": "hatchet"},
      {"label": "Matches (4 left)", "value": "matches"},
      {"label": "Military Compass", "value": "compass"},
      {"label": "Thermal Parka", "value": "parka"}
    ]},
    {"type": "choice", "id": "survival_decision", "label": "What is your survival decision?", "confirmLabel": "Commit to this action", "action": {"type": "callback", "event": "survival_decision", "collectFrom": ["inventory", "survival_decision"]}, "options": [
      {"label": "Dig snow trench & spark fire with matches", "value": "fire", "detail": "Shelter within the hour"},
      {"label": "Scavenge plane cockpit for emergency radio", "value": "scavenge", "detail": "A signal, if the radio survived"},
      {"label": "Trek down ridge toward pine forest tree line", "value": "trek", "detail": "Warmer air, longer exposure"}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "noir_thriller",
        title: "Noir Thriller: The Midnight Call",
        description: "Burner phone thriller with footsteps closing in outside.",
        category: TemplateCategory::Stories,
        badge: "Protagonist: You",
        icon: IconName::Eye,
        prompt: "Create an interactive psychological thriller roleplay game with me as the protagonist. I wake up in a safehouse at 2:47 AM with a vibrating burner phone and footsteps outside my door. Include live tension stats, a time-to-breach countdown, evidence inventory, and high-stakes dilemma choices.",
        customization_tags: &[
            CustomizationTag {
                group: "Subgenre & Atmosphere",
                options: &[
                    "Rain-Soaked Psychological Noir",
                    "Corporate Espionage & Wiretaps",
                    "Cold War Sleeper Cell",
                    "High-Society Blackmail Syndicate",
                ],
            },
            CustomizationTag {
                group: "Protagonist Archetype",
                options: &[
                    "Disgraced Investigative Journalist",
                    "Burned Counter-Intelligence Handler",
                    "Forensic Financial Auditor",
                    "Deep-Cover Alibi Specialist",
                ],
            },
            CustomizationTag {
                group: "Narrative Pacing",
                options: &[
                    "Relentless Real-Time Countdown",
                    "Methodical Detective Deduction",
                    "Double-Cross & Paranoia",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Act I: Room 402 — 2:47 AM",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Safehouse Compromised", "color": "secondary"},
      {"type": "badge", "value": "Target: You", "color": "error"}
    ]},
    {"type": "text", "value": "You jolt awake. A black burner phone glows on your nightstand: 'THEY LOCATED YOUR SAFEHOUSE. THREE OPERATIVES IN THE STAIRWELL. 90 SECONDS.' Outside the deadbolt, heavy boots pause on the carpet."},
    {"type": "countdown", "seconds": 90, "label": "Time Before Door Breach"},
    {"type": "grid", "columns": 2, "children": [
      {"type": "stat", "value": "128 BPM", "label": "Heart Rate", "description": "Adrenaline spike"},
      {"type": "stat", "value": "CRITICAL", "label": "Paranoia", "description": "Corridor alert"}
    ]},
    {"type": "chip_group", "id": "clues", "selection": "none", "chips": [
      {"label": "Encrypted Burner", "value": "burner"},
      {"label": "Sub-level Keycard", "value": "keycard"},
      {"label": "Redacted Dossier", "value": "dossier"}
    ]},
    {"type": "choice", "id": "immediate_move", "label": "Choose your immediate move:", "confirmLabel": "Commit to this move", "options": [
      {"label": "Slip onto fire escape and descend into alley", "value": "escape", "detail": "Out of the stairwell's line of sight"},
      {"label": "Answer the buzzing phone and whisper", "value": "answer", "detail": "Whoever is calling knows the safehouse"},
      {"label": "Barricade door with heavy oak dresser", "value": "barricade", "detail": "Buys minutes, not an exit"}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "fantasy_dungeon",
        title: "Arcane Chronicles: The Sunken Citadel",
        description: "Explore a rune-warded citadel managing mana and relics.",
        category: TemplateCategory::Stories,
        badge: "Dark Fantasy RPG",
        icon: IconName::Sparkles,
        prompt: "Run a dark fantasy dungeon-crawler RPG set in the Sunken Citadel of Valdris. Each turn must include rich fantasy prose, a live HUD tracking Health, Arcane Mana, and Gold, carried relics/spells as chips, and a 3-way branching choice.",
        customization_tags: &[
            CustomizationTag {
                group: "Hero Class",
                options: &[
                    "Spellsword Battlemage",
                    "Shadowstep Rogue",
                    "Oathbound Paladin",
                    "Necrotic Warlock",
                    "Runic Ranger",
                ],
            },
            CustomizationTag {
                group: "Dungeon Realm",
                options: &[
                    "The Sunken Citadel of Valdris",
                    "Obsidian Spire of the Dragon Cult",
                    "Whispering Catacombs of Eld",
                    "Clockwork Vaults of Kha-Duum",
                ],
            },
            CustomizationTag {
                group: "Campaign Style",
                options: &[
                    "Tactical Mana & Stamina HUD",
                    "Lore-Rich Roleplay & Riddles",
                    "Boss-Rush Gauntlet",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Act I: Vault of Echoes",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Sunken Citadel", "color": "secondary"},
      {"type": "badge", "value": "Ward Failing", "color": "error"}
    ]},
    {"type": "text", "value": "Knee-deep black water ripples across the mosaic floor of Valdris. Ahead, the Obsidian Seal fractures with violet witchfire as an ancient stone guardian stirs from its throne."},
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "95/100", "label": "Vitality", "description": "Arcane ward active"},
      {"type": "stat", "value": "60/80", "label": "Mana", "description": "2 spells primed"},
      {"type": "stat", "value": "140 gp", "label": "Sovereigns", "description": "Citadel coin"}
    ]},
    {"type": "chip_group", "id": "arcane_gear", "selection": "multi", "chips": [
      {"label": "Aether-Forged Runeblade", "value": "runeblade"},
      {"label": "Ward-Stone of Valdris", "value": "wardstone"},
      {"label": "Elixir of Starlight", "value": "elixir"}
    ]},
    {"type": "choice", "id": "citadel_action", "label": "How do you confront the awakening guardian?", "confirmLabel": "Channel Action", "action": {"type": "callback", "event": "citadel_decision", "collectFrom": ["arcane_gear", "citadel_action"]}, "options": [
      {"label": "Channel Mana into the fractured Obsidian Seal", "value": "restore_seal", "detail": "Costs 30 Mana to bind the colossus"},
      {"label": "Draw the Aether Runeblade and strike its core", "value": "strike_core", "detail": "High-risk melee ambush"},
      {"label": "Slip through the flooded reliquary arch", "value": "bypass_arch", "detail": "Evade combat and claim the sanctum"}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "scifi_odyssey",
        title: "Starship Odyssey: Anomaly Sector 9",
        description: "Captain a starship at a gravity anomaly balancing hull and crew.",
        category: TemplateCategory::Stories,
        badge: "Sci-Fi Command",
        icon: IconName::Globe,
        prompt: "Create an interactive sci-fi starship bridge command RPG in Anomaly Sector 9. Each turn must include vivid bridge narrative, live ship telemetry stats (Hull Integrity, Reactor Output, Crew Morale), active ship systems chips, and tactical command choices.",
        customization_tags: &[
            CustomizationTag {
                group: "Vessel Class",
                options: &[
                    "Deep-Space Science Frigate 'ISV Horizon'",
                    "Stealth Recon Corvette",
                    "Colony Ark Transport",
                    "Salvage & Mining Dreadnought",
                ],
            },
            CustomizationTag {
                group: "Sector Anomaly",
                options: &[
                    "Singularity Event Horizon",
                    "Derelict Alien Dyson Fragment",
                    "Quantum Chronosphere Storm",
                    "Rogue Bio-Mechanical Hive Ship",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Stardate 4192.6 — Sector 9",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "ISV Horizon", "color": "secondary"},
      {"type": "badge", "value": "Hull: 74%", "color": "error"}
    ]},
    {"type": "text", "value": "Proximity klaxons pulse amber across the bridge of the ISV Horizon. A crystalline alien relay orbits the singularity's accretion disk, broadcasting a mathematical prime sequence directly into your navigation computer."},
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "74%", "label": "Hull Integrity", "description": "Grav-shear stress"},
      {"type": "stat", "value": "88%", "label": "Reactor Core", "description": "Shields diverted"},
      {"type": "stat", "value": "Steady", "label": "Crew Morale", "description": "Bridge at stations"}
    ]},
    {"type": "choice", "id": "bridge_order", "label": "Captain on the bridge — issue your order:", "confirmLabel": "Transmit Order", "action": {"type": "callback", "event": "issue_bridge_order"}, "options": [
      {"label": "Launch unmanned telemetry probe into the relay", "value": "launch_probe", "detail": "Safe standoff scan before risking the hull"},
      {"label": "Divert auxiliary reactor power to grav-shields & dock", "value": "dock_relay", "detail": "Direct boarding access, heavy reactor strain"},
      {"label": "Broadcast harmonic reply on the prime frequency", "value": "broadcast_reply", "detail": "Establish first contact with the unknown sender"}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "cyberpunk_heist",
        title: "Neon Runner: Vault Zero Heist",
        description: "Heist an orbital megacorp spire managing ICE and RAM.",
        category: TemplateCategory::Stories,
        badge: "Cyberpunk Heist",
        icon: IconName::Cpu,
        prompt: "Create an interactive cyberpunk heist RPG where I infiltrate Vault Zero. Each turn must include neon-drenched narrative prose, a security trace countdown or HUD stats (Neural RAM, ICE Trace, Creds), cyberware chips, and high-stakes tactical choices.",
        customization_tags: &[
            CustomizationTag {
                group: "Operative Role",
                options: &[
                    "Neural Netrunner & Ghost Hacker",
                    "Chrome-Augmented Street Samurai",
                    "Corporate Social Infiltrator",
                    "Drone Rigging Specialist",
                ],
            },
            CustomizationTag {
                group: "Target Megacorp",
                options: &[
                    "Orbital Spire (Vault Zero)",
                    "Biotech Clone Foundry (Sub-Level 88)",
                    "Syndicate Nightclub & Data Haven",
                    "Automated Mag-Lev Armored Train",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Floor 112: Vault Zero",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Air-Gapped Vault", "color": "secondary"},
      {"type": "badge", "value": "ICE Trace: 38%", "color": "error"}
    ]},
    {"type": "text", "value": "Coolant mist curls around towering obsidian server racks on Floor 112. Your monowire is jacked directly into the terminal, but black-ICE countermeasures are beginning to triangulate your neural signature."},
    {"type": "countdown", "seconds": 120, "label": "Security Drone Sweep"},
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "12/16", "label": "Neural RAM", "description": "2 daemons running"},
      {"type": "stat", "value": "38%", "label": "ICE Trace", "description": "Stealth holding"},
      {"type": "stat", "value": "18,500¥", "label": "Escrow", "description": "Fixer payout"}
    ]},
    {"type": "choice", "id": "heist_move", "label": "Execute your next netrunning protocol:", "confirmLabel": "Execute Protocol", "action": {"type": "callback", "event": "execute_heist_move"}, "options": [
      {"label": "Deploy Spoof Daemon to freeze the ICE trace", "value": "spoof_ice", "detail": "Costs 4 Neural RAM, buys 60 extra seconds"},
      {"label": "Rip the raw neural engram shard & jack out now", "value": "rip_shard", "detail": "Triggers local alarm, secures payload"},
      {"label": "Engage Optical Camo and ghost the air-duct", "value": "camo_duct", "detail": "Bypass the drone sweep toward the lift"}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "wasteland_drifter",
        title: "Ash & Chrome: Wasteland Convoy",
        description: "Lead an armored salt-flat convoy managing fuel and raiders.",
        category: TemplateCategory::Stories,
        badge: "Post-Apocalyptic",
        icon: IconName::Flame,
        prompt: "Create a post-apocalyptic wasteland convoy survival RPG. Each turn must include atmospheric road narrative, live convoy stats (Rig Armor, Diesel Fuel, Ammo), vehicle mods/cargo chips, and high-stakes tactical road choices.",
        customization_tags: &[
            CustomizationTag {
                group: "Wasteland Zone",
                options: &[
                    "Glassed Salt Flats & Rust Highway",
                    "Sunken Metro Tunnels",
                    "Overgrown Toxic Quarantine Zone",
                    "Frozen Nuclear Winter Basin",
                ],
            },
            CustomizationTag {
                group: "Rig & Vehicle",
                options: &[
                    "Armored War-Rig Hauler",
                    "Upgraded Scavenger Interceptor",
                    "Solar-Powered Nomad Crawler",
                    "Lone Dust-Bike & Sidecar",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Mile 144: Canyon Chokepoint",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Rust Highway", "color": "secondary"},
      {"type": "badge", "value": "Fuel: 28%", "color": "error"}
    ]},
    {"type": "text", "value": "Red alkali dust hammers the reinforced windshield. Ahead, rusted shipping containers block the canyon narrows while three spiked buggy silhouettes idle on the ridge above."},
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "79%", "label": "Rig Armor", "description": "Front plow intact"},
      {"type": "stat", "value": "28%", "label": "Diesel Fuel", "description": "60 miles range"},
      {"type": "stat", "value": "42 rds", "label": "Heavy Ammo", "description": "Turret loaded"}
    ]},
    {"type": "choice", "id": "convoy_tactic", "label": "How do you take the canyon chokepoint?", "confirmLabel": "Sound the Horn", "action": {"type": "callback", "event": "commit_convoy_tactic"}, "options": [
      {"label": "Punch the Nitro Injector and ram the barricade", "value": "ram_barricade", "detail": "Burns fuel, smashes through before raiders descend"},
      {"label": "Hail the ridge buggies on open CB radio", "value": "parley_raiders", "detail": "Offer 10 gallons of water for safe passage"},
      {"label": "Cut off-road into the dry sulfur wash", "value": "detour_wash", "detail": "Avoids ambush, risks bogging down the rear axle"}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "eldritch_investigation",
        title: "Eldritch Mysteries: The Innsmouth Lantern",
        description: "Investigate 1928 harbor occult mysteries while guarding sanity.",
        category: TemplateCategory::Stories,
        badge: "Cosmic Horror",
        icon: IconName::Moon,
        prompt: "Create an interactive 1920s cosmic horror detective RPG. Each turn must include investigative prose, live HUD stats (Sanity, Resolve, Clues Found), collected occult evidence chips, and tense investigative choices.",
        customization_tags: &[
            CustomizationTag {
                group: "Era & Setting",
                options: &[
                    "1928 Fogbound New England Port",
                    "1894 Gaslit Victorian London",
                    "1974 Isolated Antarctic Research Base",
                    "Modern Deep-Sea Drilling Rig",
                ],
            },
            CustomizationTag {
                group: "Investigator Calling",
                options: &[
                    "Occult Antiquarian & Archivist",
                    "Hardboiled Private Detective",
                    "Miskatonic Field Professor",
                    "Asylum Alienist & Physician",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Case File #19: Gilman Dock",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "1928 Harbor Fog", "color": "secondary"},
      {"type": "badge", "value": "Sanity: 64%", "color": "error"}
    ]},
    {"type": "text", "value": "Salt fog presses against the rotted pilings of Gilman Dock. When you raise the verdigris brass lantern, its emerald flame reveals non-Euclidean carvings beneath the tide line — and the rhythmic tolling of a sunken bell."},
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "64%", "label": "Sanity", "description": "Whispers in the fog"},
      {"type": "stat", "value": "78%", "label": "Resolve", "description": "Steady hand"},
      {"type": "stat", "value": "4/9", "label": "Clues Found", "description": "Harbor ledger"}
    ]},
    {"type": "choice", "id": "investigator_step", "label": "How do you pursue the investigation?", "confirmLabel": "Pursue Lead", "action": {"type": "callback", "event": "investigate_innsmouth"}, "options": [
      {"label": "Descend the sea-stairs to transcribe the carvings", "value": "transcribe_carvings", "detail": "Unlocks forbidden lore, tests your Sanity"},
      {"label": "Knock on the shuttered Lighthouse Keeper's cabin", "value": "question_keeper", "detail": "Interrogate the last witness before high tide"},
      {"label": "Cross-reference the cipher in your car", "value": "decode_cipher", "detail": "Safer deduction away from the water's edge"}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "feudal_samurai",
        title: "Blades of the Shogunate: Crimson Pass",
        description: "Wandering feudal ronin balancing honor, ki, and blade edge.",
        category: TemplateCategory::Stories,
        badge: "Samurai Epic",
        icon: IconName::Shield,
        prompt: "Create an interactive feudal Japanese samurai RPG. Each turn must include evocative historical prose, live stats (Honor, Ki Focus, Blade Edge), carried weapons/scrolls chips, and meaningful Bushido or tactical choices.",
        customization_tags: &[
            CustomizationTag {
                group: "Allegiance & Path",
                options: &[
                    "Masterless Ronin Seeking Redemption",
                    "Imperial Shinobi Spy",
                    "Clan Daimyo's Sworn Retainer",
                    "Wandering Kensei Sword-Saint",
                ],
            },
            CustomizationTag {
                group: "Province & Season",
                options: &[
                    "Autumn Maple Pass in Rain",
                    "Snowbound Mountain Fortress",
                    "Lantern-Lit Castle Town Festival",
                    "Mist-Shrouded Bamboo Shrine",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Act I: Crimson Maple Pass",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Autumn Rain", "color": "secondary"},
      {"type": "badge", "value": "Stance: Poised", "color": "primary"}
    ]},
    {"type": "text", "value": "Cold autumn rain patters against your woven straw hat at the foot of Crimson Pass. Three masked magistrates of the Black Pine Clan bar the bridge, their hands resting on lacquered scabbards."},
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "85%", "label": "Honor", "description": "Oath unbroken"},
      {"type": "stat", "value": "90%", "label": "Ki Focus", "description": "Breath centered"},
      {"type": "stat", "value": "Keen", "label": "Blade Edge", "description": "Folded steel"}
    ]},
    {"type": "choice", "id": "samurai_stance", "label": "Choose your stance on the bridge:", "confirmLabel": "Commit Stance", "action": {"type": "callback", "event": "choose_samurai_action"}, "options": [
      {"label": "Drop your thumb to the guard for an Iaijutsu draw", "value": "iaijutsu_draw", "detail": "One decisive strike before their blades clear"},
      {"label": "Present the Imperial Transit Seal with a calm bow", "value": "present_seal", "detail": "Test whether the magistrates fear the Shogun"},
      {"label": "Vault the bridge rail into the misted ravine trail", "value": "ravine_path", "detail": "Preserve blood and flank unseen"}
    ]}
  ]
}"#,
    },
    InteractiveTemplate {
        id: "pirate_corsair",
        title: "Sovereign of the Tides: Black Sails",
        description: "Captain a pirate brigantine managing crew, cannons, and loot.",
        category: TemplateCategory::Stories,
        badge: "High Seas RPG",
        icon: IconName::Compass,
        prompt: "Create an interactive Golden Age of Piracy naval RPG. Each turn must include rich nautical narrative, live ship & crew stats (Hull & Sails, Crew Loyalty, Doubloons), ship hold chips, and captain's quarterdeck choices.",
        customization_tags: &[
            CustomizationTag {
                group: "Ship & Flag",
                options: &[
                    "32-Gun Brigantine 'The Obsidian Wake'",
                    "Swift Sloop 'Sea Viper'",
                    "Captured Galleon 'Gilded Sovereign'",
                    "Privateer Frigate 'Stormcrow'",
                ],
            },
            CustomizationTag {
                group: "Waters & Chart",
                options: &[
                    "Hurricane-Wracked Shattered Isles",
                    "Imperial Treasure Fleet Trade Route",
                    "Cursed Sargasso Shipwreck Graveyard",
                    "Volcanic Smuggler's Archipelago",
                ],
            },
        ],
        offline_demo_json: r#"{
  "type": "card",
  "title": "Logbook: Devil's Reef",
  "children": [
    {"type": "row", "children": [
      {"type": "badge", "value": "Obsidian Wake", "color": "secondary"},
      {"type": "badge", "value": "Wind: Gale NE", "color": "primary"}
    ]},
    {"type": "text", "value": "Spray lashes the quarterdeck of the Obsidian Wake. Through your brass spyglass, a crippled Spanish treasure galleon limps toward the razor-sharp coral of Devil's Reef — with a Royal Navy frigate closing fast astern."},
    {"type": "grid", "columns": 3, "children": [
      {"type": "stat", "value": "88%", "label": "Hull & Sails", "description": "Topgallants full"},
      {"type": "stat", "value": "76%", "label": "Crew Loyalty", "description": "Hungry for gold"},
      {"type": "stat", "value": "1,420", "label": "Doubloons", "description": "Strongbox"}
    ]},
    {"type": "choice", "id": "captain_order", "label": "Orders from the helm, Captain?", "confirmLabel": "Give the Order", "action": {"type": "callback", "event": "helm_command"}, "options": [
      {"label": "Thread the Smuggler's Channel to board the galleon", "value": "board_galleon", "detail": "High-skill reef navigation to seize the silver"},
      {"label": "Run out the guns & rake the Navy frigate's masts", "value": "cripple_frigate", "detail": "Chain-shot broadside to slow the hunter"},
      {"label": "Hoist False Spanish Colors and signal for tow", "value": "ruse_de_guerre", "detail": "Deceive both vessels until alongside"}
    ]}
  ]
}"#,
    },
];

pub fn build_adaptive_whiteboard_prompt(
    seed_title: Option<&str>,
    seed_prompt: Option<&str>,
) -> String {
    let mut out = String::from(
        "Open an Interactive AI Adaptive Whiteboard (Co-Design Studio) in gestu-ui BEFORE launching the final experience. ",
    );
    if let Some(t) = seed_title.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!(
            "We are adapting and expanding the concept: \"{t}\". "
        ));
    }
    if let Some(p) = seed_prompt.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("Base concept: {p} "));
    }
    out.push_str(
        "Do NOT start Act I or Screen 1 yet. Instead, render a creative interactive whiteboard screen where YOU invent and propose tailored worldbuilding pillars, unexpected plot twists or dashboard modules, starting perks/loadouts, a tone/complexity slider, and a custom hook text_input. Group your invented suggestions into clear cards and a multi-select \"choice\" node whose confirmation collects every control on the whiteboard so I can review, mix, and launch the customized experience on the next turn.",
    );
    out
}

pub fn compose_customized_prompt(
    template: &InteractiveTemplate,
    selected: &BTreeMap<String, String>,
    story_length: Option<StoryLength>,
) -> String {
    let mut out = String::from(template.prompt);
    if !selected.is_empty() {
        let pairs: Vec<String> = selected.iter().map(|(k, v)| format!("{k}: {v}")).collect();
        out.push_str(" Custom configuration: ");
        out.push_str(&pairs.join(", "));
        out.push('.');
    }
    if let Some(len) = story_length {
        out.push_str(&format!(
            " Story length ({}): {}",
            len.key(),
            len.direction()
        ));
    }
    out
}

// ---------------------------------------------------------------------------
// Studio Local State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ActivePreview {
    key: String,
    title: String,
    category: String,
    description: String,
    node_json: String,
    widget_html: Option<String>,
    source_kind: &'static str,
}

#[derive(Debug, Clone)]
struct CustomizerState {
    template_id: &'static str,
    selected_options: BTreeMap<String, String>,
    story_length: StoryLength,
    prompt_text: String,
    surprise_counter: usize,
}

impl CustomizerState {
    fn for_template(tpl: &InteractiveTemplate) -> Self {
        let mut selected = BTreeMap::new();
        for tag in tpl.customization_tags {
            if let Some(first) = tag.options.first() {
                selected.insert(tag.group.to_string(), (*first).to_string());
            }
        }
        let story_length = StoryLength::Standard;
        let prompt_text = compose_customized_prompt(
            tpl,
            &selected,
            (tpl.category == TemplateCategory::Stories).then_some(story_length),
        );
        Self {
            template_id: tpl.id,
            selected_options: selected,
            story_length,
            prompt_text,
            surprise_counter: 0,
        }
    }
}

struct StudioViewState {
    mode: StudioMode,
    category_filter: TemplateCategory,
    playground_budget: i32,
    blank_roleplay_seed: String,
    customizer: Option<CustomizerState>,
    preview: Option<ActivePreview>,
    show_source: bool,
    preview_store: Arc<Mutex<DynamicUiStore>>,
    last_callback: Option<String>,
    saved_preview_flash: Option<String>,
    confirm_delete_saved_id: Option<String>,
}

impl Default for StudioViewState {
    fn default() -> Self {
        Self {
            mode: StudioMode::DashboardsAndTools,
            category_filter: TemplateCategory::All,
            playground_budget: 3500,
            blank_roleplay_seed: String::new(),
            customizer: None,
            preview: Some(ActivePreview {
                key: "studio-playground".to_string(),
                title: "Reactive Budget Sandbox".to_string(),
                category: "Playground".to_string(),
                description: "Zero-latency local gestu-ui calculator".to_string(),
                node_json: REACTIVE_PLAYGROUND_DEMO_JSON.to_string(),
                widget_html: None,
                source_kind: "REACTIVE PLAYGROUND",
            }),
            show_source: false,
            preview_store: Arc::new(Mutex::new(DynamicUiStore::default())),
            last_callback: None,
            saved_preview_flash: None,
            confirm_delete_saved_id: None,
        }
    }
}

static STUDIO_STATE: OnceLock<Mutex<StudioViewState>> = OnceLock::new();

fn studio_state() -> &'static Mutex<StudioViewState> {
    STUDIO_STATE.get_or_init(|| Mutex::new(StudioViewState::default()))
}

thread_local! {
    static ROLEPLAY_INPUT_ENTITY: RefCell<Option<Entity<InputState>>> = const { RefCell::new(None) };
    static CUSTOMIZER_PROMPT_ENTITY: RefCell<Option<(String, Entity<TextareaState>)>> = const { RefCell::new(None) };
}

fn launch_studio_prompt_in_chat(
    ctrl: &Arc<AppController>,
    prompt: String,
    app: &mut gpui_kit::App,
) {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return;
    }
    *write_recover(&ctrl.active_route) = AppRoute::Chat;
    ctrl.new_conversation();
    ctrl.send_user_message(trimmed.to_string());
    app.refresh_windows();
}

fn load_template_demo(tpl: &InteractiveTemplate) {
    let mut st = lock_recover(&studio_state());
    st.preview = Some(ActivePreview {
        key: format!("studio-demo-{}", tpl.id),
        title: tpl.title.to_string(),
        category: tpl.category.label().to_string(),
        description: tpl.description.to_string(),
        node_json: tpl.offline_demo_json.to_string(),
        widget_html: None,
        source_kind: "INSTANT DEMO",
    });
    st.show_source = false;
    st.last_callback = None;
    st.saved_preview_flash = None;
}

fn open_customizer_for(tpl: &InteractiveTemplate) {
    let custom = CustomizerState::for_template(tpl);
    let mut st = lock_recover(&studio_state());
    st.customizer = Some(custom);
    CUSTOMIZER_PROMPT_ENTITY.with(|slot| *slot.borrow_mut() = None);
}

// ---------------------------------------------------------------------------
// Public Entrypoint (exact signature required by shell.rs)
// ---------------------------------------------------------------------------

pub fn render_studio(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    cx_app: &gpui_kit::App,
) -> impl IntoElement {
    register_controller(Arc::clone(ctrl));

    let saved_store = SavedAppsStore::new(ctrl.settings.clone());
    let saved_apps = saved_store.list();

    let (
        mode,
        category_filter,
        playground_budget,
        blank_roleplay_seed,
        customizer,
        preview,
        show_source,
        preview_store,
        last_callback,
        saved_preview_flash,
        confirm_delete_saved_id,
    ) = {
        let st = lock_recover(&studio_state());
        (
            st.mode,
            st.category_filter,
            st.playground_budget,
            st.blank_roleplay_seed.clone(),
            st.customizer.clone(),
            st.preview.clone(),
            st.show_source,
            st.preview_store.clone(),
            st.last_callback.clone(),
            st.saved_preview_flash.clone(),
            st.confirm_delete_saved_id.clone(),
        )
    };

    let line = hairline(palette);
    let saved_count = saved_apps.len();

    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(argb_to_hsla(palette.background))
        .flex()
        .flex_col()
        // Top Header + Mode Pills
        .child(
            div()
                .w_full()
                .px(px(GestuSpacing::XXL))
                .pt(px(GestuSpacing::XL))
                .pb(px(GestuSpacing::MD))
                .border_b_1()
                .border_color(line)
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::MD))
                .child(page_header(
                    "Interactive Studio",
                    "Adaptive dashboards, interactive tools, roleplay & saved live apps",
                    palette,
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .child(mode_pill(
                            "studio-mode-dashboards",
                            "Dashboards & Tools",
                            IconName::LayoutDashboard,
                            mode == StudioMode::DashboardsAndTools,
                            palette,
                            |app| {
                                lock_recover(&studio_state()).mode = StudioMode::DashboardsAndTools;
                                app.refresh_windows();
                            },
                        ))
                        .child(mode_pill(
                            "studio-mode-roleplay",
                            "Roleplay & Stories",
                            IconName::BookOpen,
                            mode == StudioMode::RoleplayAndStories,
                            palette,
                            |app| {
                                lock_recover(&studio_state()).mode = StudioMode::RoleplayAndStories;
                                app.refresh_windows();
                            },
                        ))
                        .child(mode_pill(
                            "studio-mode-saved",
                            SharedString::from(format!("Saved Library ({saved_count})")),
                            IconName::Bookmark,
                            mode == StudioMode::SavedLibrary,
                            palette,
                            |app| {
                                lock_recover(&studio_state()).mode = StudioMode::SavedLibrary;
                                app.refresh_windows();
                            },
                        )),
                ),
        )
        // Split Body: Scrollable Left Catalog/Customizer + Right Live Preview & Runner (460px)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .flex_row()
                // Left Pane
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_y_scrollbar()
                        .px(px(GestuSpacing::XXL))
                        .py(px(GestuSpacing::LG))
                        .flex()
                        .flex_col()
                        .gap(px(GestuSpacing::LG))
                        // Prompt Customizer Panel (if active)
                        .when_some(customizer, |el, cust| {
                            if let Some(tpl) =
                                STUDIO_TEMPLATES.iter().find(|t| t.id == cust.template_id)
                            {
                                el.child(render_customizer_panel(ctrl, palette, cx_app, tpl, &cust))
                            } else {
                                el
                            }
                        })
                        // Active Mode Content
                        .child(match mode {
                            StudioMode::DashboardsAndTools => render_dashboards_mode(
                                ctrl,
                                palette,
                                category_filter,
                                playground_budget,
                            )
                            .into_any_element(),
                            StudioMode::RoleplayAndStories => {
                                render_roleplay_mode(ctrl, palette, cx_app, &blank_roleplay_seed)
                                    .into_any_element()
                            }
                            StudioMode::SavedLibrary => render_saved_library_mode(
                                ctrl,
                                palette,
                                &saved_apps,
                                confirm_delete_saved_id.as_deref(),
                            )
                            .into_any_element(),
                        }),
                )
                // Right Live Preview & Runner Pane (~460px)
                .child(render_preview_pane(
                    ctrl,
                    palette,
                    preview.as_ref(),
                    show_source,
                    preview_store,
                    last_callback.as_deref(),
                    saved_preview_flash.as_deref(),
                )),
        )
}

fn mode_pill(
    id: &'static str,
    label: impl Into<SharedString>,
    ic: IconName,
    selected: bool,
    palette: &GestuPalette,
    on_click: impl Fn(&mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(13.0))
        .py(px(7.0))
        .rounded(px(GestuRadius::PILL))
        .bg(if selected {
            argb_to_hsla(palette.secondary_container)
        } else {
            argb_to_hsla(palette.surface_container)
        })
        .border_1()
        .border_color(if selected {
            argb_alpha(palette.secondary, 0.55)
        } else {
            hairline(palette)
        })
        .hover(|s| s.opacity(0.92))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .on_click(move |_, _, app| on_click(app))
        .child(icon(
            ic,
            px(14.0),
            if selected {
                argb_to_hsla(palette.on_secondary_container)
            } else {
                argb_to_hsla(palette.primary)
            },
        ))
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if selected {
                    argb_to_hsla(palette.on_secondary_container)
                } else {
                    argb_to_hsla(palette.on_background)
                })
                .child(label.into()),
        )
}

// ---------------------------------------------------------------------------
// Mode 1: Dashboards & Tools
// ---------------------------------------------------------------------------

fn render_dashboards_mode(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    filter: TemplateCategory,
    budget: i32,
) -> impl IntoElement {
    let ctrl_wb = ctrl.clone();
    let ctrl_pg = ctrl.clone();
    let line = hairline(palette);

    let all_dash_tools: Vec<&InteractiveTemplate> = STUDIO_TEMPLATES
        .iter()
        .filter(|t| t.category != TemplateCategory::Stories)
        .collect();
    let filtered: Vec<&InteractiveTemplate> = all_dash_tools
        .iter()
        .copied()
        .filter(|t| filter == TemplateCategory::All || t.category == filter)
        .collect();

    let daily_living = ((budget as f32 * 0.70) / 30.0) as i32;
    let monthly_savings = (budget as f32 * 0.30) as i32;
    let progress = ((budget as f32) / 10_000.0).clamp(0.05, 1.0);

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::LG))
        // Adaptive Whiteboard Hero Card (pro_glow_card_plate)
        .child(
            pro_glow_card_plate(palette)
                .w_full()
                .min_w_0()
                .p(px(GestuSpacing::LG))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_start()
                        .justify_between()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(GestuSpacing::MD))
                                .child(row_icon_tile(palette, IconName::WandSparkles))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(px(15.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(argb_to_hsla(palette.on_background))
                                                .child("Start with AI Adaptive Whiteboard"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                                .child("Co-design custom dashboards, tools, or RPG worlds before launching."),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.primary_container))
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child("CO-DESIGN STUDIO"),
                        ),
                )
                .child(
                    div()
                        .pt(px(GestuSpacing::XS))
                        .flex()
                        .flex_row()
                        .items_center()
                        .child(
                            div()
                                .id("studio-launch-whiteboard")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(8.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.primary))
                                .hover(|s| s.opacity(0.90))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_primary))
                                .on_click(move |_, _, app| {
                                    launch_studio_prompt_in_chat(
                                        &ctrl_wb,
                                        build_adaptive_whiteboard_prompt(None, None),
                                        app,
                                    );
                                })
                                .child(icon(
                                    IconName::Sparkles,
                                    px(14.0),
                                    argb_to_hsla(palette.on_primary),
                                ))
                                .child("Launch Adaptive Whiteboard"),
                        ),
                ),
        )
        // Reactive Playground Card (Zero-Latency Local Reactivity Demo)
        .child(
            card_plate(palette)
                .w_full()
                .min_w_0()
                .p(px(GestuSpacing::LG))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::MD))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(GestuSpacing::SM))
                                .child(icon(
                                    IconName::Zap,
                                    px(16.0),
                                    argb_to_hsla(palette.primary),
                                ))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("Reactive Playground"),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(GestuRadius::SNUG))
                                .bg(argb_alpha(palette.primary, 0.14))
                                .font_family("JetBrains Mono")
                                .text_size(px(10.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(argb_to_hsla(palette.primary))
                                .child("0 MS LOCAL"),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Monthly Budget Target"),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .id("studio-pg-dec")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(3.0))
                                        .rounded(px(GestuRadius::SNUG))
                                        .bg(argb_to_hsla(palette.surface_container_high))
                                        .hover(|s| s.opacity(0.85))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::BOLD)
                                        .on_click(|_, _, app| {
                                            let mut st = lock_recover(&studio_state());
                                            st.playground_budget =
                                                (st.playground_budget - 500).max(500);
                                            app.refresh_windows();
                                        })
                                        .child("−"),
                                )
                                .child(
                                    div()
                                        .font_family("JetBrains Mono")
                                        .text_size(px(14.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(argb_to_hsla(palette.primary))
                                        .child(format!("${budget}/mo")),
                                )
                                .child(
                                    div()
                                        .id("studio-pg-inc")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(3.0))
                                        .rounded(px(GestuRadius::SNUG))
                                        .bg(argb_to_hsla(palette.surface_container_high))
                                        .hover(|s| s.opacity(0.85))
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::BOLD)
                                        .on_click(|_, _, app| {
                                            let mut st = lock_recover(&studio_state());
                                            st.playground_budget =
                                                (st.playground_budget + 500).min(10_000);
                                            app.refresh_windows();
                                        })
                                        .child("+"),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.surface_container_highest))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui_kit::relative(progress))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.primary)),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .gap(px(GestuSpacing::SM))
                        .child(playground_metric_tile(
                            "Daily Spend Allowance",
                            &format!("${daily_living}/day"),
                            palette,
                        ))
                        .child(playground_metric_tile(
                            "Monthly Savings (30%)",
                            &format!("${monthly_savings}/mo"),
                            palette,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .id("studio-pg-run-node")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::CONTROL))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .on_click(|_, _, app| {
                                    let mut st = lock_recover(&studio_state());
                                    st.preview = Some(ActivePreview {
                                        key: "studio-playground".to_string(),
                                        title: "Reactive Budget Sandbox".to_string(),
                                        category: "Playground".to_string(),
                                        description: "Zero-latency local gestu-ui calculator"
                                            .to_string(),
                                        node_json: REACTIVE_PLAYGROUND_DEMO_JSON.to_string(),
                                        widget_html: None,
                                        source_kind: "REACTIVE PLAYGROUND",
                                    });
                                    st.show_source = false;
                                    app.refresh_windows();
                                })
                                .child(icon(
                                    IconName::Play,
                                    px(12.5),
                                    argb_to_hsla(palette.primary),
                                ))
                                .child("Run Local Calc Node"),
                        )
                        .child(
                            div()
                                .id("studio-pg-generate-ai")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(GestuRadius::CONTROL))
                                .bg(argb_to_hsla(palette.primary_container))
                                .hover(|s| s.opacity(0.90))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .on_click(move |_, _, app| {
                                    let prompt = format!(
                                        "Build an interactive personal expense tracker in gestu-ui with a monthly budget target of ${budget}, daily spend allowance breakdown, category progress bars, an add-expense form, and a recent transaction table with summary metrics."
                                    );
                                    launch_studio_prompt_in_chat(&ctrl_pg, prompt, app);
                                })
                                .child(icon(
                                    IconName::Sparkles,
                                    px(12.5),
                                    argb_to_hsla(palette.on_primary_container),
                                ))
                                .child(format!("Generate ${budget} Tracker with AI")),
                        ),
                ),
        )
        // Category Filter Pills
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(GestuSpacing::SM))
                .children(TemplateCategory::DASHBOARD_FILTERS.iter().copied().map(|cat| {
                    let selected = filter == cat;
                    let label = if cat == TemplateCategory::All {
                        format!("{} ({})", cat.label(), all_dash_tools.len())
                    } else {
                        cat.label().to_string()
                    };
                    div()
                        .id(SharedString::from(format!("studio-cat-{:?}", cat)))
                        .cursor_pointer()
                        .px(px(11.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::CHIP))
                        .bg(if selected {
                            argb_to_hsla(palette.secondary_container)
                        } else {
                            argb_to_hsla(palette.surface_container)
                        })
                        .border_1()
                        .border_color(if selected {
                            argb_alpha(palette.secondary, 0.50)
                        } else {
                            line
                        })
                        .hover(|s| s.opacity(0.92))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .on_click(move |_, _, app| {
                            lock_recover(&studio_state()).category_filter = cat;
                            app.refresh_windows();
                        })
                        .child(icon(
                            cat.icon(),
                            px(12.5),
                            if selected {
                                argb_to_hsla(palette.on_secondary_container)
                            } else {
                                argb_to_hsla(palette.primary)
                            },
                        ))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if selected {
                                    argb_to_hsla(palette.on_secondary_container)
                                } else {
                                    argb_to_hsla(palette.on_background)
                                })
                                .child(label),
                        )
                })),
        )
        // 2-Column Template Grid
        .child(render_template_grid(&filtered, palette))
}

fn playground_metric_tile(
    label: &'static str,
    value: &str,
    palette: &GestuPalette,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .p(px(10.0))
        .rounded(px(GestuRadius::CHIP))
        .bg(argb_to_hsla(palette.surface_container))
        .border_1()
        .border_color(hairline(palette))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(11.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(label),
        )
        .child(
            div()
                .font_family("JetBrains Mono")
                .text_size(px(15.0))
                .font_weight(FontWeight::BOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(value.to_string()),
        )
}

// ---------------------------------------------------------------------------
// Mode 2: Roleplay & Stories
// ---------------------------------------------------------------------------

fn render_roleplay_mode(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    cx_app: &gpui_kit::App,
    blank_seed: &str,
) -> impl IntoElement {
    let line = hairline(palette);
    let stories: Vec<&InteractiveTemplate> = STUDIO_TEMPLATES
        .iter()
        .filter(|t| t.category == TemplateCategory::Stories)
        .collect();

    let rp_entity = ROLEPLAY_INPUT_ENTITY.with(|slot| slot.borrow().clone());
    let live_text = rp_entity
        .as_ref()
        .map(|ent| ent.read(cx_app).value().to_string())
        .unwrap_or_else(|| blank_seed.to_string());

    let input_box = if let Some(ent) = rp_entity.clone() {
        div()
            .w_full()
            .rounded(px(GestuRadius::CONTROL))
            .bg(argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(line)
            .px(px(10.0))
            .py(px(4.0))
            .child(Input::new(&ent).appearance(false).bordered(false))
            .into_any_element()
    } else {
        let seed_init = blank_seed.to_string();
        div()
            .id("studio-rp-input-init")
            .w_full()
            .cursor_text()
            .rounded(px(GestuRadius::CONTROL))
            .bg(argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(line)
            .px(px(10.0))
            .py(px(8.0))
            .text_size(px(13.0))
            .text_color(if seed_init.is_empty() {
                argb_alpha(palette.on_surface_variant, 0.78)
            } else {
                argb_to_hsla(palette.on_background)
            })
            .on_mouse_down(MouseButton::Left, move |_, window, app| {
                let initial = lock_recover(&studio_state()).blank_roleplay_seed.clone();
                let ent = app.new(|cx_in| {
                    let mut s = InputState::new(window, cx_in)
                        .placeholder("Describe your setting, protagonist, or twist...");
                    if !initial.is_empty() {
                        s = s.default_value(initial);
                    }
                    s
                });
                let fh = ent.read(app).focus_handle(app);
                fh.focus(window, app);
                ROLEPLAY_INPUT_ENTITY.with(|slot| *slot.borrow_mut() = Some(ent));
                app.refresh_windows();
            })
            .child(if seed_init.is_empty() {
                "Describe your setting, protagonist, or twist...".to_string()
            } else {
                seed_init
            })
            .into_any_element()
    };

    let ctrl_start = ctrl.clone();
    let ctrl_wb = ctrl.clone();
    let scenario_for_start = live_text.clone();

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::LG))
        // Blank Roleplay Starter Card
        .child(
            card_plate(palette)
                .w_full()
                .min_w_0()
                .p(px(GestuSpacing::LG))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::MD))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::MD))
                        .child(row_icon_tile(palette, IconName::BookOpen))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("Start a Blank Roleplay"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child("Pick a seed or type any premise — Gestu builds a live HUD and branching choices."),
                                ),
                        ),
                )
                .child(input_box)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(6.0))
                        .children(ROLEPLAY_SEEDS.iter().copied().enumerate().map(|(idx, seed)| {
                            let is_sel = live_text.trim() == seed;
                            div()
                                .id(SharedString::from(format!("studio-rp-seed-{idx}")))
                                .cursor_pointer()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(if is_sel {
                                    argb_to_hsla(palette.secondary_container)
                                } else {
                                    argb_to_hsla(palette.surface_container)
                                })
                                .border_1()
                                .border_color(if is_sel {
                                    argb_alpha(palette.secondary, 0.50)
                                } else {
                                    line
                                })
                                .text_size(px(11.5))
                                .text_color(if is_sel {
                                    argb_to_hsla(palette.on_secondary_container)
                                } else {
                                    argb_to_hsla(palette.on_background)
                                })
                                .on_click(move |_, window, app| {
                                    lock_recover(&studio_state()).blank_roleplay_seed =
                                        seed.to_string();
                                    ROLEPLAY_INPUT_ENTITY.with(|slot| {
                                        if let Some(ent) = slot.borrow().as_ref() {
                                            ent.update(app, |st, cx_in| {
                                                st.set_value(seed, window, cx_in)
                                            });
                                        }
                                    });
                                    app.refresh_windows();
                                })
                                .child(seed)
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .id("studio-rp-start")
                                .cursor_pointer()
                                .px(px(14.0))
                                .py(px(8.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.primary))
                                .hover(|s| s.opacity(0.90))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_primary))
                                .on_click(move |_, _, app| {
                                    let current = ROLEPLAY_INPUT_ENTITY
                                        .with(|slot| {
                                            slot.borrow()
                                                .as_ref()
                                                .map(|ent| ent.read(app).value().to_string())
                                        })
                                        .unwrap_or_else(|| scenario_for_start.clone());
                                    let trimmed = current.trim();
                                    let prompt = if trimmed.is_empty() {
                                        build_adaptive_whiteboard_prompt(None, None)
                                    } else {
                                        format!(
                                            "Start an interactive roleplay in gestu-ui based on this scenario: {trimmed}. Present rich narrative prose, status HUD, and 3 interactive choices each turn."
                                        )
                                    };
                                    launch_studio_prompt_in_chat(&ctrl_start, prompt, app);
                                })
                                .child(icon(
                                    IconName::Play,
                                    px(13.0),
                                    argb_to_hsla(palette.on_primary),
                                ))
                                .child("Start Roleplay"),
                        )
                        .child(
                            div()
                                .id("studio-rp-whiteboard")
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(8.0))
                                .rounded(px(GestuRadius::PILL))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .on_click(move |_, _, app| {
                                    launch_studio_prompt_in_chat(
                                        &ctrl_wb,
                                        build_adaptive_whiteboard_prompt(None, None),
                                        app,
                                    );
                                })
                                .child("Suggest a World"),
                        ),
                ),
        )
        // 9 Story Templates in 2-Column Grid
        .child(render_template_grid(&stories, palette))
}

// ---------------------------------------------------------------------------
// Shared 2-Column Template Grid
// ---------------------------------------------------------------------------

fn render_template_grid(
    templates: &[&'static InteractiveTemplate],
    palette: &GestuPalette,
) -> impl IntoElement {
    let line = hairline(palette);
    let mut col = div().w_full().flex().flex_col().gap(px(GestuSpacing::MD));
    for chunk in templates.chunks(2) {
        let mut row = div().w_full().flex().flex_row().gap(px(GestuSpacing::MD));
        for tpl in chunk {
            let t_demo = *tpl;
            let t_cust = *tpl;
            row = row.child(
                card_plate(palette)
                    .flex_1()
                    .min_w_0()
                    .p(px(GestuSpacing::MD))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .gap(px(GestuSpacing::MD))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(GestuSpacing::SM))
                            // Top metadata row: category + badge
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family("JetBrains Mono")
                                            .text_size(px(10.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(tpl.category.label().to_uppercase()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(GestuRadius::SNUG))
                                            .bg(argb_alpha(palette.primary, 0.12))
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.primary))
                                            .child(tpl.badge),
                                    ),
                            )
                            // Icon + Title + Description
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_start()
                                    .gap(px(GestuSpacing::SM))
                                    .child(row_icon_tile(palette, tpl.icon))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .child(
                                                div()
                                                    .text_size(px(13.5))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(argb_to_hsla(palette.on_background))
                                                    .child(tpl.title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .line_height(px(17.0))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(tpl.description),
                                            ),
                                    ),
                            ),
                    )
                    // Card Actions: Instant Demo + Customize
                    .child(
                        div()
                            .pt(px(GestuSpacing::XS))
                            .border_t_1()
                            .border_color(line)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(GestuSpacing::SM))
                            .child(
                                div()
                                    .id(SharedString::from(format!("studio-demo-btn-{}", tpl.id)))
                                    .flex_1()
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(GestuRadius::CONTROL))
                                    .bg(argb_to_hsla(palette.primary_container))
                                    .hover(|s| s.opacity(0.90))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(5.0))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_primary_container))
                                    .on_click(move |_, _, app| {
                                        load_template_demo(t_demo);
                                        app.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::Zap,
                                        px(12.0),
                                        argb_to_hsla(palette.on_primary_container),
                                    ))
                                    .child("Instant Demo"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("studio-cust-btn-{}", tpl.id)))
                                    .flex_1()
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(GestuRadius::CONTROL))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .border_1()
                                    .border_color(line)
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(5.0))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .on_click(move |_, _, app| {
                                        open_customizer_for(t_cust);
                                        app.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::SlidersHorizontal,
                                        px(12.0),
                                        argb_to_hsla(palette.on_surface_variant),
                                    ))
                                    .child("Customize"),
                            ),
                    ),
            );
        }
        if chunk.len() == 1 {
            row = row.child(div().flex_1().min_w_0());
        }
        col = col.child(row);
    }
    col
}

// ---------------------------------------------------------------------------
// Prompt Customizer Panel (PromptCustomizerSheet.kt)
// ---------------------------------------------------------------------------

fn render_customizer_panel(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    cx_app: &gpui_kit::App,
    tpl: &'static InteractiveTemplate,
    cust: &CustomizerState,
) -> impl IntoElement {
    let line = hairline(palette);
    let is_story = tpl.category == TemplateCategory::Stories;

    let prompt_entity = CUSTOMIZER_PROMPT_ENTITY.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|(tid, _)| tid == tpl.id)
            .map(|(_, ent)| ent.clone())
    });

    let live_prompt = prompt_entity
        .as_ref()
        .map(|ent| ent.read(cx_app).value().to_string())
        .unwrap_or_else(|| cust.prompt_text.clone());

    let prompt_editor_el = if let Some(ent) = prompt_entity.clone() {
        div()
            .w_full()
            .rounded(px(GestuRadius::CONTROL))
            .bg(argb_to_hsla(palette.surface_container_lowest))
            .border_1()
            .border_color(line)
            .p(px(8.0))
            .child(Textarea::new(&ent).appearance(false).bordered(false))
            .into_any_element()
    } else {
        let seed_prompt = cust.prompt_text.clone();
        let tid = tpl.id.to_string();
        div()
            .id(SharedString::from(format!(
                "studio-cust-prompt-init-{}",
                tpl.id
            )))
            .w_full()
            .cursor_text()
            .rounded(px(GestuRadius::CONTROL))
            .bg(argb_to_hsla(palette.surface_container_lowest))
            .border_1()
            .border_color(line)
            .p(px(10.0))
            .text_size(px(12.0))
            .line_height(px(18.0))
            .text_color(argb_to_hsla(palette.on_background))
            .on_mouse_down(MouseButton::Left, move |_, window, app| {
                let text = lock_recover(&studio_state())
                    .customizer
                    .as_ref()
                    .map(|c| c.prompt_text.clone())
                    .unwrap_or_else(|| seed_prompt.clone());
                let ent = app.new(|cx_in| {
                    TextareaState::new(window, cx_in)
                        .auto_grow(3, 8)
                        .default_value(text)
                });
                let fh = ent.read(app).focus_handle(app);
                fh.focus(window, app);
                CUSTOMIZER_PROMPT_ENTITY.with(|slot| {
                    *slot.borrow_mut() = Some((tid.clone(), ent));
                });
                app.refresh_windows();
            })
            .child(cust.prompt_text.clone())
            .into_any_element()
    };

    let ctrl_gen = ctrl.clone();
    let ctrl_wb = ctrl.clone();
    let fallback_prompt_gen = live_prompt.clone();
    let fallback_prompt_wb = live_prompt.clone();

    let mut groups_col = div().w_full().flex().flex_col().gap(px(GestuSpacing::SM));
    for tag in tpl.customization_tags {
        let selected_val = cust.selected_options.get(tag.group).map(String::as_str);
        let group_name = tag.group;
        let mut chip_row = div().w_full().flex().flex_row().flex_wrap().gap(px(6.0));
        for (opt_idx, opt) in tag.options.iter().copied().enumerate() {
            let is_sel = selected_val == Some(opt);
            chip_row = chip_row.child(
                div()
                    .id(SharedString::from(format!(
                        "studio-tag-{}-{group_name}-{opt_idx}",
                        tpl.id
                    )))
                    .cursor_pointer()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(GestuRadius::CHIP))
                    .bg(if is_sel {
                        argb_to_hsla(palette.secondary_container)
                    } else {
                        argb_to_hsla(palette.surface_container)
                    })
                    .border_1()
                    .border_color(if is_sel {
                        argb_alpha(palette.secondary, 0.50)
                    } else {
                        line
                    })
                    .text_size(px(11.5))
                    .font_weight(if is_sel {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if is_sel {
                        argb_to_hsla(palette.on_secondary_container)
                    } else {
                        argb_to_hsla(palette.on_background)
                    })
                    .on_click(move |_, window, app| {
                        let next_prompt = {
                            let mut st = lock_recover(&studio_state());
                            if let Some(c) = st.customizer.as_mut() {
                                c.selected_options
                                    .insert(group_name.to_string(), opt.to_string());
                                c.prompt_text = compose_customized_prompt(
                                    tpl,
                                    &c.selected_options,
                                    is_story.then_some(c.story_length),
                                );
                                Some(c.prompt_text.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(p) = next_prompt {
                            CUSTOMIZER_PROMPT_ENTITY.with(|slot| {
                                if let Some((_, ent)) = slot.borrow().as_ref() {
                                    ent.update(app, |s, cx_in| s.set_value(p, window, cx_in));
                                }
                            });
                        }
                        app.refresh_windows();
                    })
                    .child(opt),
            );
        }
        groups_col = groups_col.child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.primary))
                        .child(tag.group),
                )
                .child(chip_row),
        );
    }

    card_plate(palette)
        .w_full()
        .p(px(GestuSpacing::LG))
        .border_color(argb_alpha(palette.primary, 0.45))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::MD))
        // Customizer Header
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(GestuSpacing::MD))
                        .child(row_icon_tile(palette, tpl.icon))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(15.0))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child(format!("Customize: {}", tpl.title)),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(tpl.description),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id("studio-cust-surprise")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(GestuRadius::SMALL))
                                .bg(argb_alpha(palette.primary, 0.12))
                                .hover(|s| s.opacity(0.88))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.primary))
                                .on_click(move |_, window, app| {
                                    let next_prompt = {
                                        let mut st = lock_recover(&studio_state());
                                        if let Some(c) = st.customizer.as_mut() {
                                            c.surprise_counter = c.surprise_counter.wrapping_add(1);
                                            let seed = (chrono::Utc::now().timestamp_millis()
                                                as usize)
                                                .wrapping_add(c.surprise_counter * 17);
                                            for (idx, tag) in
                                                tpl.customization_tags.iter().enumerate()
                                            {
                                                if !tag.options.is_empty() {
                                                    let pick = (seed + idx * 7) % tag.options.len();
                                                    c.selected_options.insert(
                                                        tag.group.to_string(),
                                                        tag.options[pick].to_string(),
                                                    );
                                                }
                                            }
                                            c.prompt_text = compose_customized_prompt(
                                                tpl,
                                                &c.selected_options,
                                                is_story.then_some(c.story_length),
                                            );
                                            Some(c.prompt_text.clone())
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some(p) = next_prompt {
                                        CUSTOMIZER_PROMPT_ENTITY.with(|slot| {
                                            if let Some((_, ent)) = slot.borrow().as_ref() {
                                                ent.update(app, |s, cx_in| {
                                                    s.set_value(p, window, cx_in)
                                                });
                                            }
                                        });
                                    }
                                    app.refresh_windows();
                                })
                                .child(icon(
                                    IconName::RefreshCw,
                                    px(12.0),
                                    argb_to_hsla(palette.primary),
                                ))
                                .child("Surprise Me"),
                        )
                        .child(
                            div()
                                .id("studio-cust-reset")
                                .cursor_pointer()
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(GestuRadius::SMALL))
                                .bg(argb_to_hsla(palette.surface_container))
                                .border_1()
                                .border_color(line)
                                .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                .text_size(px(11.5))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .on_click(move |_, window, app| {
                                    let fresh = CustomizerState::for_template(tpl);
                                    let p = fresh.prompt_text.clone();
                                    lock_recover(&studio_state()).customizer = Some(fresh);
                                    CUSTOMIZER_PROMPT_ENTITY.with(|slot| {
                                        if let Some((_, ent)) = slot.borrow().as_ref() {
                                            ent.update(app, |s, cx_in| {
                                                s.set_value(p, window, cx_in)
                                            });
                                        }
                                    });
                                    app.refresh_windows();
                                })
                                .child("Reset"),
                        )
                        .child(
                            div()
                                .id("studio-cust-close")
                                .cursor_pointer()
                                .w(px(26.0))
                                .h(px(26.0))
                                .rounded(px(GestuRadius::SMALL))
                                .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_click(|_, _, app| {
                                    lock_recover(&studio_state()).customizer = None;
                                    CUSTOMIZER_PROMPT_ENTITY.with(|slot| *slot.borrow_mut() = None);
                                    app.refresh_windows();
                                })
                                .child(icon(
                                    IconName::X,
                                    px(14.0),
                                    argb_to_hsla(palette.on_surface_variant),
                                )),
                        ),
                ),
        )
        // Parameter groups
        .child(groups_col)
        // StoryLength pills (for story templates only)
        .when(is_story, |el| {
            el.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.primary))
                            .child("Story Length"),
                    )
                    .child(div().flex().flex_row().gap(px(6.0)).children(
                        StoryLength::ALL.iter().copied().map(|len| {
                            let is_sel = cust.story_length == len;
                            div()
                                .id(SharedString::from(format!(
                                    "studio-story-len-{}",
                                    len.key()
                                )))
                                .cursor_pointer()
                                .px(px(11.0))
                                .py(px(5.0))
                                .rounded(px(GestuRadius::CHIP))
                                .bg(if is_sel {
                                    argb_to_hsla(palette.secondary_container)
                                } else {
                                    argb_to_hsla(palette.surface_container)
                                })
                                .border_1()
                                .border_color(if is_sel {
                                    argb_alpha(palette.secondary, 0.50)
                                } else {
                                    line
                                })
                                .text_size(px(11.5))
                                .font_weight(if is_sel {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_sel {
                                    argb_to_hsla(palette.on_secondary_container)
                                } else {
                                    argb_to_hsla(palette.on_background)
                                })
                                .on_click(move |_, window, app| {
                                    let next_prompt = {
                                        let mut st = lock_recover(&studio_state());
                                        if let Some(c) = st.customizer.as_mut() {
                                            c.story_length = len;
                                            c.prompt_text = compose_customized_prompt(
                                                tpl,
                                                &c.selected_options,
                                                Some(len),
                                            );
                                            Some(c.prompt_text.clone())
                                        } else {
                                            None
                                        }
                                    };
                                    if let Some(p) = next_prompt {
                                        CUSTOMIZER_PROMPT_ENTITY.with(|slot| {
                                            if let Some((_, ent)) = slot.borrow().as_ref() {
                                                ent.update(app, |s, cx_in| {
                                                    s.set_value(p, window, cx_in)
                                                });
                                            }
                                        });
                                    }
                                    app.refresh_windows();
                                })
                                .child(len.label())
                        }),
                    )),
            )
        })
        // Editable Prompt Preview
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_surface_variant))
                        .child("Editable Prompt Preview (click to edit before launching)"),
                )
                .child(prompt_editor_el),
        )
        // Action Row: Instant Demo + Adapt in Whiteboard + Generate with AI
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .id("studio-cust-instant-demo")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.primary_container))
                        .hover(|s| s.opacity(0.90))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary_container))
                        .on_click(move |_, _, app| {
                            load_template_demo(tpl);
                            app.refresh_windows();
                        })
                        .child(icon(
                            IconName::Zap,
                            px(13.0),
                            argb_to_hsla(palette.on_primary_container),
                        ))
                        .child("Instant Demo"),
                )
                .child(
                    div()
                        .id("studio-cust-whiteboard")
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.surface_container))
                        .border_1()
                        .border_color(line)
                        .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, _, app| {
                            let current = CUSTOMIZER_PROMPT_ENTITY
                                .with(|slot| {
                                    slot.borrow()
                                        .as_ref()
                                        .map(|(_, ent)| ent.read(app).value().to_string())
                                })
                                .unwrap_or_else(|| fallback_prompt_wb.clone());
                            lock_recover(&studio_state()).customizer = None;
                            let wb =
                                build_adaptive_whiteboard_prompt(Some(tpl.title), Some(&current));
                            launch_studio_prompt_in_chat(&ctrl_wb, wb, app);
                        })
                        .child("Adapt in Whiteboard"),
                )
                .child(
                    div()
                        .id("studio-cust-generate-ai")
                        .cursor_pointer()
                        .px(px(14.0))
                        .py(px(8.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.primary))
                        .hover(|s| s.opacity(0.90))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary))
                        .on_click(move |_, _, app| {
                            let current = CUSTOMIZER_PROMPT_ENTITY
                                .with(|slot| {
                                    slot.borrow()
                                        .as_ref()
                                        .map(|(_, ent)| ent.read(app).value().to_string())
                                })
                                .unwrap_or_else(|| fallback_prompt_gen.clone());
                            lock_recover(&studio_state()).customizer = None;
                            launch_studio_prompt_in_chat(&ctrl_gen, current, app);
                        })
                        .child(icon(
                            IconName::Sparkles,
                            px(13.0),
                            argb_to_hsla(palette.on_primary),
                        ))
                        .child("Generate with AI"),
                ),
        )
}

// ---------------------------------------------------------------------------
// Mode 3: Saved Library
// ---------------------------------------------------------------------------

fn render_saved_library_mode(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    apps: &[SavedInteractiveApp],
    confirm_delete_id: Option<&str>,
) -> impl IntoElement {
    let line = hairline(palette);
    if apps.is_empty() {
        return card_plate(palette)
            .w_full()
            .p(px(GestuSpacing::XXL))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(GestuSpacing::SM))
            .child(row_icon_tile(palette, IconName::Bookmark))
            .child(
                div()
                    .text_size(px(14.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb_to_hsla(palette.on_background))
                    .child("Your Saved Studio Library is empty"),
            )
            .child(
                div()
                    .max_w(px(420.0))
                    .text_center()
                    .text_size(px(12.5))
                    .line_height(px(19.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child("Click \"Save to Studio\" on any interactive gestu-ui card in Chat, any Live Widget, or from the Live Preview toolbar to keep your favorite apps here."),
            )
            .into_any_element();
    }

    let mut col = div().w_full().flex().flex_col().gap(px(GestuSpacing::MD));
    for chunk in apps.chunks(2) {
        let mut row = div().w_full().flex().flex_row().gap(px(GestuSpacing::MD));
        for saved in chunk {
            let has_widget = saved
                .widget_html
                .as_deref()
                .is_some_and(|h| !h.trim().is_empty());
            let is_confirming = confirm_delete_id == Some(saved.id.as_str());
            let ts_label =
                DateTime::from_timestamp_millis(saved.updated_at_ms.max(saved.created_at_ms))
                    .map(|dt| {
                        let local: DateTime<Local> = dt.into();
                        local.format("%Y-%m-%d %H:%M").to_string()
                    })
                    .unwrap_or_default();

            let run_app = saved.clone();
            let open_html = saved.widget_html.clone();
            let ctrl_open = ctrl.clone();
            let pal_open = palette.clone();
            let copy_src = saved
                .widget_html
                .clone()
                .filter(|h| !h.trim().is_empty())
                .unwrap_or_else(|| saved.node_json.clone());
            let ctrl_copy = ctrl.clone();
            let title_copy = saved.title.clone();
            let del_id = saved.id.clone();
            let ask_id = saved.id.clone();
            let ctrl_del = ctrl.clone();

            row = row.child(
                card_plate(palette)
                    .flex_1()
                    .min_w_0()
                    .p(px(GestuSpacing::MD))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .gap(px(GestuSpacing::MD))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(GestuSpacing::XS))
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .px(px(7.0))
                                            .py(px(2.0))
                                            .rounded(px(GestuRadius::SNUG))
                                            .bg(if has_widget {
                                                argb_to_hsla(palette.secondary_container)
                                            } else {
                                                argb_to_hsla(palette.primary_container)
                                            })
                                            .text_size(px(10.0))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(if has_widget {
                                                argb_to_hsla(palette.on_secondary_container)
                                            } else {
                                                argb_to_hsla(palette.on_primary_container)
                                            })
                                            .child(if has_widget {
                                                "LIVE WIDGET"
                                            } else {
                                                "GESTU-UI"
                                            }),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family("JetBrains Mono")
                                            .text_size(px(10.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(ts_label),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_background))
                                    .child(saved.title.clone()),
                            )
                            .when(!saved.description.trim().is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(12.0))
                                        .text_color(argb_to_hsla(palette.on_surface_variant))
                                        .child(saved.description.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .pt(px(GestuSpacing::XS))
                            .border_t_1()
                            .border_color(line)
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "studio-saved-run-{}",
                                        saved.id
                                    )))
                                    .cursor_pointer()
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .bg(argb_to_hsla(palette.primary))
                                    .hover(|s| s.opacity(0.90))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_primary))
                                    .on_click(move |_, _, app| {
                                        let mut st = lock_recover(&studio_state());
                                        st.preview = Some(ActivePreview {
                                            key: format!("studio-saved-{}", run_app.id),
                                            title: run_app.title.clone(),
                                            category: run_app.category.clone(),
                                            description: run_app.description.clone(),
                                            node_json: run_app.node_json.clone(),
                                            widget_html: run_app.widget_html.clone(),
                                            source_kind: if run_app.widget_html.is_some() {
                                                "SAVED LIVE WIDGET"
                                            } else {
                                                "SAVED APP"
                                            },
                                        });
                                        st.show_source = false;
                                        st.last_callback = None;
                                        st.saved_preview_flash = None;
                                        app.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::Play,
                                        px(11.5),
                                        argb_to_hsla(palette.on_primary),
                                    ))
                                    .child("Run in Preview"),
                            )
                            .when_some(open_html.filter(|h| !h.trim().is_empty()), |el, html| {
                                el.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "studio-saved-open-{}",
                                            saved.id
                                        )))
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(5.0))
                                        .rounded(px(GestuRadius::SMALL))
                                        .bg(argb_to_hsla(palette.secondary_container))
                                        .hover(|s| s.opacity(0.90))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(argb_to_hsla(palette.on_secondary_container))
                                        .on_click(move |_, _, _| {
                                            crate::live_widget::open_widget_window(
                                                &ctrl_open, &html, &pal_open,
                                            );
                                        })
                                        .child(icon(
                                            IconName::ExternalLink,
                                            px(11.5),
                                            argb_to_hsla(palette.on_secondary_container),
                                        ))
                                        .child("Open Live Window"),
                                )
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "studio-saved-copy-{}",
                                        saved.id
                                    )))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .bg(argb_to_hsla(palette.surface_container))
                                    .border_1()
                                    .border_color(line)
                                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .on_click(move |_, _, app| {
                                        app.write_to_clipboard(ClipboardItem::new_string(
                                            copy_src.clone(),
                                        ));
                                        let _ =
                                            ctrl_copy.ui_tx.send(UiNotification::StatusMessage(
                                                format!("Copied source for \"{title_copy}\""),
                                            ));
                                    })
                                    .child(icon(
                                        IconName::Copy,
                                        px(11.5),
                                        argb_to_hsla(palette.on_surface_variant),
                                    ))
                                    .child("Copy Source"),
                            )
                            .child(if is_confirming {
                                div()
                                    .id(SharedString::from(format!(
                                        "studio-saved-del-yes-{}",
                                        saved.id
                                    )))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .bg(argb_to_hsla(palette.error))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_error))
                                    .on_click(move |_, _, app| {
                                        let store = SavedAppsStore::new(ctrl_del.settings.clone());
                                        store.remove(&del_id);
                                        lock_recover(&studio_state()).confirm_delete_saved_id =
                                            None;
                                        app.refresh_windows();
                                    })
                                    .child("Confirm Delete?")
                                    .into_any_element()
                            } else {
                                div()
                                    .id(SharedString::from(format!(
                                        "studio-saved-del-{}",
                                        saved.id
                                    )))
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .hover(|s| s.bg(argb_alpha(palette.error, 0.14)))
                                    .text_size(px(11.5))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .on_click(move |_, _, app| {
                                        lock_recover(&studio_state()).confirm_delete_saved_id =
                                            Some(ask_id.clone());
                                        app.refresh_windows();
                                    })
                                    .child("Delete")
                                    .into_any_element()
                            }),
                    ),
            );
        }
        if chunk.len() == 1 {
            row = row.child(div().flex_1().min_w_0());
        }
        col = col.child(row);
    }
    col.into_any_element()
}

// ---------------------------------------------------------------------------
// Right Pane: Live Preview & Runner (~460px)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_preview_pane(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    preview: Option<&ActivePreview>,
    show_source: bool,
    preview_store: Arc<Mutex<DynamicUiStore>>,
    last_callback: Option<&str>,
    saved_flash: Option<&str>,
) -> impl IntoElement {
    let line = hairline(palette);
    let sem = GestuSemantics::for_palette(palette);

    div()
        .w(px(460.0))
        .flex_shrink_0()
        .h_full()
        .bg(argb_to_hsla(palette.surface_container_low))
        .border_l_1()
        .border_color(line)
        .flex()
        .flex_col()
        // Preview Header & Toolbar
        .child(
            div()
                .px(px(GestuSpacing::LG))
                .py(px(GestuSpacing::MD))
                .border_b_1()
                .border_color(line)
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::SM))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(GestuSpacing::SM))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .w(px(7.0))
                                        .h(px(7.0))
                                        .rounded(px(GestuRadius::PILL))
                                        .bg(argb_to_hsla(palette.secondary)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_background))
                                        .child("Live Preview & Runner"),
                                ),
                        )
                        .when_some(preview, |el, p| {
                            el.child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .px(px(7.0))
                                    .py(px(2.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .bg(argb_to_hsla(palette.secondary_container))
                                    .font_family("JetBrains Mono")
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(argb_to_hsla(palette.on_secondary_container))
                                    .child(p.source_kind),
                            )
                        }),
                )
                .when_some(preview, |el, p| {
                    let save_p = p.clone();
                    let ctrl_save = ctrl.clone();
                    let html_open = p.widget_html.clone();
                    let ctrl_open = ctrl.clone();
                    let pal_open = palette.clone();
                    let is_html = p.widget_html.as_deref().is_some_and(|h| !h.trim().is_empty());

                    el.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("studio-preview-save")
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .bg(argb_to_hsla(palette.primary_container))
                                    .hover(|s| s.opacity(0.90))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_primary_container))
                                    .on_click(move |_, _, app| {
                                        let store = SavedAppsStore::new(ctrl_save.settings.clone());
                                        let saved = store.save_or_update(SavedInteractiveApp {
                                            id: String::new(),
                                            title: save_p.title.clone(),
                                            category: save_p.category.clone(),
                                            description: save_p.description.clone(),
                                            node_json: save_p.node_json.clone(),
                                            widget_html: save_p.widget_html.clone(),
                                            created_at_ms: 0,
                                            updated_at_ms: 0,
                                        });
                                        lock_recover(&studio_state()).saved_preview_flash =
                                            Some(format!("Saved \"{}\" to Library", saved.title));
                                        let _ = ctrl_save.ui_tx.send(
                                            UiNotification::StatusMessage(format!(
                                                "Saved \"{}\" to Interactive Studio",
                                                saved.title
                                            )),
                                        );
                                        app.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::Save,
                                        px(11.5),
                                        argb_to_hsla(palette.on_primary_container),
                                    ))
                                    .child("Save to Studio"),
                            )
                            .child(
                                div()
                                    .id("studio-preview-toggle-src")
                                    .cursor_pointer()
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .bg(if show_source {
                                        argb_to_hsla(palette.secondary_container)
                                    } else {
                                        argb_to_hsla(palette.surface_container)
                                    })
                                    .border_1()
                                    .border_color(line)
                                    .hover(|s| s.opacity(0.90))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(11.0))
                                    .text_color(if show_source {
                                        argb_to_hsla(palette.on_secondary_container)
                                    } else {
                                        argb_to_hsla(palette.on_surface_variant)
                                    })
                                    .on_click(|_, _, app| {
                                        let mut st = lock_recover(&studio_state());
                                        st.show_source = !st.show_source;
                                        app.refresh_windows();
                                    })
                                    .child(icon(
                                        IconName::Code,
                                        px(11.5),
                                        argb_to_hsla(palette.on_surface_variant),
                                    ))
                                    .child(if show_source {
                                        if is_html { "Hide HTML" } else { "Hide JSON" }
                                    } else if is_html {
                                        "View HTML"
                                    } else {
                                        "View JSON"
                                    }),
                            )
                            .when_some(html_open.filter(|h| !h.trim().is_empty()), |tb, html| {
                                tb.child(
                                    div()
                                        .id("studio-preview-open-live")
                                        .cursor_pointer()
                                        .px(px(9.0))
                                        .py(px(5.0))
                                        .rounded(px(GestuRadius::SMALL))
                                        .bg(argb_to_hsla(palette.primary))
                                        .hover(|s| s.opacity(0.90))
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(4.0))
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb_to_hsla(palette.on_primary))
                                        .on_click(move |_, _, _| {
                                            crate::live_widget::open_widget_window(
                                                &ctrl_open, &html, &pal_open,
                                            );
                                        })
                                        .child(icon(
                                            IconName::ExternalLink,
                                            px(11.5),
                                            argb_to_hsla(palette.on_primary),
                                        ))
                                        .child("Open Live Window"),
                                )
                            })
                            .child(
                                div()
                                    .id("studio-preview-clear")
                                    .cursor_pointer()
                                    .px(px(8.0))
                                    .py(px(5.0))
                                    .rounded(px(GestuRadius::SMALL))
                                    .hover(|s| s.bg(argb_alpha(palette.on_background, 0.08)))
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(palette.on_surface_variant))
                                    .on_click(|_, _, app| {
                                        let mut st = lock_recover(&studio_state());
                                        st.preview = None;
                                        st.show_source = false;
                                        st.last_callback = None;
                                        st.saved_preview_flash = None;
                                        app.refresh_windows();
                                    })
                                    .child("Clear"),
                            ),
                    )
                }),
        )
        // Preview Runner Scrollable Body
        .child(
            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p(px(GestuSpacing::LG))
                .flex()
                .flex_col()
                .gap(px(GestuSpacing::MD))
                .when_some(saved_flash.map(str::to_string), |el, msg| {
                    el.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(sem.status_ok_container))
                            .border_1()
                            .border_color(argb_alpha(sem.status_ok, 0.45))
                            .text_size(px(11.5))
                            .text_color(argb_to_hsla(sem.on_status_ok_container))
                            .child(msg),
                    )
                })
                .when_some(last_callback.map(str::to_string), |el, cb_text| {
                    let ctrl_send_cb = ctrl.clone();
                    let cb_prompt = cb_text.clone();
                    el.child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(sem.status_info_container))
                            .border_1()
                            .border_color(argb_alpha(sem.status_info, 0.45))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .font_family("JetBrains Mono")
                                    .text_size(px(11.0))
                                    .text_color(argb_to_hsla(sem.on_status_info_container))
                                    .child(format!("Preview event: {cb_text}")),
                            )
                            .child(
                                div()
                                    .id("studio-preview-send-cb-chat")
                                    .cursor_pointer()
                                    .self_start()
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(GestuRadius::PILL))
                                    .bg(argb_to_hsla(palette.primary))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb_to_hsla(palette.on_primary))
                                    .on_click(move |_, _, app| {
                                        launch_studio_prompt_in_chat(&ctrl_send_cb, cb_prompt.clone(), app);
                                    })
                                    .child("Continue in Chat →"),
                            ),
                    )
                })
                .child(match preview {
                    None => div()
                        .w_full()
                        .py(px(48.0))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(GestuSpacing::SM))
                        .child(row_icon_tile(palette, IconName::Play))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_background))
                                .child("No active preview"),
                        )
                        .child(
                            div()
                                .max_w(px(300.0))
                                .text_center()
                                .text_size(px(12.0))
                                .line_height(px(18.0))
                                .text_color(argb_to_hsla(palette.on_surface_variant))
                                .child("Pick \"Instant Demo\" on any template or \"Run in Preview\" on a saved app to interact with it live here."),
                        )
                        .into_any_element(),
                    Some(p) => {
                        let mut container = div().w_full().flex().flex_col().gap(px(GestuSpacing::MD));

                        if let Some(html) = p.widget_html.as_deref().filter(|h| !h.trim().is_empty()) {
                            let w = crate::live_widget::sanitize_cached(html);
                            let html_open = html.to_string();
                            let ctrl_open = ctrl.clone();
                            let pal_open = palette.clone();
                            container = container.child(
                                card_plate(palette)
                                    .w_full()
                                    .p(px(GestuSpacing::LG))
                                    .flex()
                                    .flex_col()
                                    .gap(px(GestuSpacing::SM))
                                    .child(
                                        div()
                                            .text_size(px(14.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(p.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .line_height(px(18.0))
                                            .text_color(argb_to_hsla(palette.on_surface_variant))
                                            .child(format!(
                                                "Sandboxed HTML Live Widget ({} lines) — running live inline, or pop out in a dedicated WebView2 window.",
                                                html.lines().count()
                                            )),
                                    )
                                    .when(!w.findings.is_empty(), |el| {
                                        let notes: Vec<&'static str> =
                                            w.findings.iter().map(|f| f.note()).collect();
                                        el.child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(argb_to_hsla(palette.tertiary))
                                                .child(notes.join(" ")),
                                        )
                                    })
                                    .child(crate::inline_widget::inline_area(
                                        &format!("studio-preview-{}", p.key),
                                        html,
                                        palette,
                                    ))
                                    .child(
                                        div().pt(px(4.0)).child(
                                            div()
                                                .id("studio-preview-widget-launch")
                                                .cursor_pointer()
                                                .self_start()
                                                .px(px(14.0))
                                                .py(px(8.0))
                                                .rounded(px(GestuRadius::PILL))
                                                .bg(argb_to_hsla(palette.primary))
                                                .hover(|s| s.opacity(0.90))
                                                .flex()
                                                .flex_row()
                                                .items_center()
                                                .gap(px(6.0))
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb_to_hsla(palette.on_primary))
                                                .on_click(move |_, _, _| {
                                                    crate::live_widget::open_widget_window(
                                                        &ctrl_open, &html_open, &pal_open,
                                                    );
                                                })
                                                .child(icon(
                                                    IconName::ExternalLink,
                                                    px(13.0),
                                                    argb_to_hsla(palette.on_primary),
                                                ))
                                                .child("Open Live Window"),
                                        ),
                                    ),
                            );
                        } else {
                            let diag = crate::ui::dynamic_ui::parse_ui_with_diagnostics(&p.node_json);
                            if let Some(node) = diag.node {
                                let on_cb: UiCallbackFn = Arc::new(|event, fields| {
                                    let mut pairs: Vec<String> = fields
                                        .into_iter()
                                        .map(|(k, v)| format!("{k}={v}"))
                                        .collect();
                                    pairs.sort();
                                    let msg = if pairs.is_empty() {
                                        format!("[UI Action: {event}]")
                                    } else {
                                        format!("[UI Action: {event}] {}", pairs.join(", "))
                                    };
                                    lock_recover(&studio_state()).last_callback = Some(msg);
                                });
                                container = container.child(render_gestu_ui_preview(
                                    &node,
                                    palette,
                                    &p.key,
                                    preview_store,
                                    on_cb,
                                ));
                            } else {
                                let err_msg = diag
                                    .error
                                    .unwrap_or_else(|| "Could not parse gestu-ui JSON for preview.".to_string());
                                container = container.child(
                                    card_plate(palette)
                                        .p(px(GestuSpacing::MD))
                                        .text_size(px(12.5))
                                        .text_color(argb_to_hsla(palette.error))
                                        .child(err_msg),
                                );
                            }
                        }

                        if show_source {
                            let raw_src = p
                                .widget_html
                                .as_deref()
                                .filter(|h| !h.trim().is_empty())
                                .unwrap_or(&p.node_json)
                                .to_string();
                            let copy_src = raw_src.clone();
                            container = container.child(
                                div()
                                    .w_full()
                                    .rounded(px(GestuRadius::CHIP))
                                    .border_1()
                                    .border_color(line)
                                    .bg(argb_to_hsla(palette.surface_container_lowest))
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .px(px(10.0))
                                            .py(px(6.0))
                                            .border_b_1()
                                            .border_color(line)
                                            .flex()
                                            .flex_row()
                                            .items_center()
                                            .justify_between()
                                            .child(
                                                div()
                                                    .font_family("JetBrains Mono")
                                                    .text_size(px(10.5))
                                                    .text_color(argb_to_hsla(
                                                        palette.on_surface_variant,
                                                    ))
                                                    .child(if p.widget_html.is_some() {
                                                        "HTML SOURCE"
                                                    } else {
                                                        "GESTU-UI JSON"
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .id("studio-preview-copy-src")
                                                    .cursor_pointer()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(GestuRadius::SNUG))
                                                    .hover(|s| {
                                                        s.bg(argb_alpha(palette.on_background, 0.08))
                                                    })
                                                    .text_size(px(10.5))
                                                    .text_color(argb_to_hsla(palette.primary))
                                                    .on_click(move |_, _, app| {
                                                        app.write_to_clipboard(
                                                            ClipboardItem::new_string(
                                                                copy_src.clone(),
                                                            ),
                                                        );
                                                    })
                                                    .child("Copy"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .max_h(px(280.0))
                                            .overflow_y_scrollbar()
                                            .p(px(10.0))
                                            .font_family("JetBrains Mono")
                                            .text_size(px(11.0))
                                            .line_height(px(16.5))
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(raw_src),
                                    ),
                            );
                        }

                        container.into_any_element()
                    }
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_studio_templates_have_valid_gestu_ui_demo_json() {
        let story_count = STUDIO_TEMPLATES
            .iter()
            .filter(|t| t.category == TemplateCategory::Stories)
            .count();
        let dash_tool_count = STUDIO_TEMPLATES
            .iter()
            .filter(|t| t.category != TemplateCategory::Stories)
            .count();

        assert_eq!(story_count, 9, "expected 9 roleplay & story templates");
        assert!(
            dash_tool_count >= 8,
            "expected 8+ dashboard & tool templates"
        );

        assert!(
            parse_gestu_ui(REACTIVE_PLAYGROUND_DEMO_JSON).is_some(),
            "reactive playground demo JSON must parse cleanly"
        );

        for tpl in STUDIO_TEMPLATES {
            assert!(!tpl.id.is_empty());
            assert!(!tpl.title.is_empty());
            assert!(!tpl.prompt.is_empty());
            let parsed = parse_gestu_ui(tpl.offline_demo_json);
            assert!(
                parsed.is_some(),
                "template `{}` offline_demo_json failed to parse as GestuUiNode",
                tpl.id
            );
        }
    }

    #[test]
    fn compose_customized_prompt_appends_tags_and_story_length() {
        let story = STUDIO_TEMPLATES
            .iter()
            .find(|t| t.id == "adventure_survival")
            .expect("survival story");
        let mut opts = BTreeMap::new();
        opts.insert(
            "Biome & Hazard".to_string(),
            "Sub-Zero Alpine Blizzard (-14°F)".to_string(),
        );
        opts.insert("Companion".to_string(), "Solo Survivor".to_string());

        let composed = compose_customized_prompt(story, &opts, Some(StoryLength::Short));
        assert!(composed.starts_with(story.prompt));
        assert!(composed.contains("Custom configuration:"));
        assert!(composed.contains("Companion: Solo Survivor"));
        assert!(composed.contains("Story length (short):"));
        assert!(composed.contains(StoryLength::Short.direction()));
    }

    #[test]
    fn adaptive_whiteboard_prompt_includes_optional_seed() {
        let open = build_adaptive_whiteboard_prompt(None, None);
        assert!(open.contains("Adaptive Whiteboard"));
        assert!(open.contains("gestu-ui"));

        let seeded = build_adaptive_whiteboard_prompt(Some("Budget Hub"), Some("Track spending"));
        assert!(seeded.contains("Budget Hub"));
        assert!(seeded.contains("Track spending"));
    }

    #[test]
    fn studio_demos_have_hidden_quiz_reveals_and_seeded_local_calc() {
        use crate::ui::dynamic_ui::{
            GestuUiNode, UiAction, eval_formula, resolve_choice_action, seed_card_defaults,
        };

        fn find_by_id<'a>(node: &'a GestuUiNode, target: &str) -> Option<&'a GestuUiNode> {
            if node.node_id() == Some(target) {
                return Some(node);
            }
            match node {
                GestuUiNode::Column { children, .. }
                | GestuUiNode::Row { children, .. }
                | GestuUiNode::Card { children, .. }
                | GestuUiNode::Grid { children, .. }
                | GestuUiNode::Accordion { children, .. } => {
                    children.iter().find_map(|c| find_by_id(c, target))
                }
                GestuUiNode::Tabs { tabs, .. } => tabs
                    .iter()
                    .find_map(|t| t.children.iter().find_map(|c| find_by_id(c, target))),
                _ => None,
            }
        }

        // Quiz answers start hidden until toggled
        let trivia = STUDIO_TEMPLATES.iter().find(|t| t.id == "trivia_quiz").unwrap();
        let trivia_node = parse_gestu_ui(trivia.offline_demo_json).unwrap();
        let answer = find_by_id(&trivia_node, "answer_reveal").expect("answer_reveal");
        assert!(answer.is_initially_hidden());

        let vocab = STUDIO_TEMPLATES.iter().find(|t| t.id == "vocab_drill").unwrap();
        let vocab_node = parse_gestu_ui(vocab.offline_demo_json).unwrap();
        let meaning = find_by_id(&vocab_node, "meaning_reveal").expect("meaning_reveal");
        assert!(meaning.is_initially_hidden());

        // Calculator demos evaluate local_calc immediately on seeded defaults
        let check_calcs = |name: &str, json: &str| {
            let node = parse_gestu_ui(json).expect(name);
            let mut store = DynamicUiStore::default();
            seed_card_defaults(&node, &mut store, name);
            let vars = &store.card(name).unwrap().values;
            fn collect_formulas<'a>(n: &'a GestuUiNode, out: &mut Vec<&'a str>) {
                match n {
                    GestuUiNode::Button {
                        action: Some(UiAction::LocalCalc { formula, .. }),
                        ..
                    } => out.push(formula.as_str()),
                    GestuUiNode::Column { children, .. }
                    | GestuUiNode::Row { children, .. }
                    | GestuUiNode::Card { children, .. }
                    | GestuUiNode::Grid { children, .. }
                    | GestuUiNode::Accordion { children, .. } => {
                        for c in children {
                            collect_formulas(c, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut formulas = Vec::new();
            collect_formulas(&node, &mut formulas);
            assert!(!formulas.is_empty(), "{name} should have local_calc formulas");
            for f in formulas {
                assert!(
                    eval_formula(f, vars).is_some(),
                    "{name} formula `{f}` failed with seeded defaults: {vars:?}"
                );
            }
        };
        check_calcs("playground", REACTIVE_PLAYGROUND_DEMO_JSON);
        check_calcs(
            "mortgage_calc",
            STUDIO_TEMPLATES.iter().find(|t| t.id == "mortgage_calc").unwrap().offline_demo_json,
        );
        check_calcs(
            "bill_split",
            STUDIO_TEMPLATES.iter().find(|t| t.id == "bill_split").unwrap().offline_demo_json,
        );

        // Choice demos with custom collectFrom always retain their own choice id
        for tpl in STUDIO_TEMPLATES {
            let node = parse_gestu_ui(tpl.offline_demo_json).unwrap();
            fn verify_choices(n: &GestuUiNode, tpl_id: &str) {
                match n {
                    GestuUiNode::Choice { id, action, .. } => {
                        let resolved = resolve_choice_action(id, action.as_ref());
                        if let UiAction::Callback { collect_from, .. } = resolved
                            && !collect_from.is_empty()
                        {
                            assert!(
                                collect_from.contains(id),
                                "template `{tpl_id}` choice `{id}` missing from collectFrom: {collect_from:?}"
                            );
                        }
                    }
                    GestuUiNode::Column { children, .. }
                    | GestuUiNode::Row { children, .. }
                    | GestuUiNode::Card { children, .. }
                    | GestuUiNode::Grid { children, .. }
                    | GestuUiNode::Accordion { children, .. } => {
                        for c in children {
                            verify_choices(c, tpl_id);
                        }
                    }
                    _ => {}
                }
            }
            verify_choices(&node, tpl.id);
        }
    }
}
