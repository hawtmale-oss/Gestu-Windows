use serde_json::{Map, Value, json};
mod portable;
pub use portable::merge_from_json;
use std::collections::BTreeSet;

use crate::db::{ConversationStore, DbError};
use crate::models::Conversation;
use crate::settings::{
    AppSettings, KEY_AGENT_MEMORIES, KEY_CONFIGURED_SERVICES, KEY_CURRENT_SERVICE_ID,
    KEY_HEARTBEAT_CONFIG, KEY_HEARTBEAT_LOG, KEY_HEARTBEAT_PROMPT, KEY_MCP_SERVERS,
    KEY_MEMORY_ENABLED, KEY_MEMORY_WRITES_ENABLED, KEY_SCHEDULED_TASKS, KEY_SCHEDULING_ENABLED,
    KEY_SOUL, KEY_TOOL_PREFIX,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ImportSection {
    Services,
    Soul,
    Memory,
    Scheduling,
    Heartbeat,
    Email,
    Tools,
    Mcp,
    Conversations,
}

impl ImportSection {
    pub const ALL: &'static [ImportSection] = &[
        Self::Services,
        Self::Soul,
        Self::Memory,
        Self::Scheduling,
        Self::Heartbeat,
        Self::Email,
        Self::Tools,
        Self::Mcp,
        Self::Conversations,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Services => "Services & API Keys",
            Self::Soul => "Soul / Persona",
            Self::Memory => "Memories",
            Self::Scheduling => "Scheduled Tasks",
            Self::Heartbeat => "Heartbeat",
            Self::Email => "Email accounts & passwords",
            Self::Tools => "Tool Toggles",
            Self::Mcp => "MCP Servers",
            Self::Conversations => "Conversations",
        }
    }
}

pub fn export_to_json(
    settings: &AppSettings,
    db: Option<&ConversationStore>,
    sections: &BTreeSet<ImportSection>,
) -> Result<Value, DbError> {
    let mut root = Map::new();
    root.insert("version".into(), json!(1));

    if sections.contains(&ImportSection::Services) {
        let instances = settings.configured_service_instances();
        root.insert(
            KEY_CURRENT_SERVICE_ID.into(),
            Value::String(settings.current_service_id()),
        );
        root.insert(
            KEY_CONFIGURED_SERVICES.into(),
            serde_json::to_value(&instances)?,
        );
        let mut per_instance = Vec::new();
        for inst in &instances {
            let snapshot = settings.instance_snapshot(&inst.instance_id);
            if !snapshot.matches_instance(inst, false) {
                return Err(DbError::Migration(
                    "Providers changed during export. Try again.".into(),
                ));
            }
            let mut obj = Map::new();
            obj.insert("instanceId".into(), json!(inst.instance_id));
            obj.insert("api_key".into(), Value::String(snapshot.api_key().into()));
            obj.insert("model_id".into(), Value::String(snapshot.model_id().into()));
            obj.insert("base_url".into(), Value::String(snapshot.base_url().into()));
            obj.insert(
                "use_custom_model".into(),
                Value::Bool(snapshot.use_custom_model()),
            );
            obj.insert(
                "custom_model_id".into(),
                Value::String(snapshot.custom_model_id().into()),
            );
            obj.insert(
                "thinking_mode".into(),
                Value::String(snapshot.thinking_mode().into()),
            );
            obj.insert("enabled".into(), Value::Bool(snapshot.enabled()));
            per_instance.push(Value::Object(obj));
        }
        root.insert("instance_settings".into(), Value::Array(per_instance));
    }

    if sections.contains(&ImportSection::Soul) {
        root.insert(KEY_SOUL.into(), Value::String(settings.soul_text()));
    }

    if sections.contains(&ImportSection::Memory) {
        root.insert(
            KEY_MEMORY_ENABLED.into(),
            Value::Bool(settings.is_memory_enabled()),
        );
        root.insert(
            KEY_MEMORY_WRITES_ENABLED.into(),
            Value::Bool(settings.raw_memory_writes_enabled()),
        );
        let mems: Value = settings
            .get_string(KEY_AGENT_MEMORIES)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!([]));
        root.insert(KEY_AGENT_MEMORIES.into(), mems);
    }

    if sections.contains(&ImportSection::Scheduling) {
        root.insert(
            KEY_SCHEDULING_ENABLED.into(),
            Value::Bool(settings.is_scheduling_enabled()),
        );
        let tasks: Value = settings
            .get_string(KEY_SCHEDULED_TASKS)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| json!([]));
        root.insert(KEY_SCHEDULED_TASKS.into(), tasks);
    }

    if sections.contains(&ImportSection::Heartbeat) {
        if let Some(cfg) = settings
            .get_string(KEY_HEARTBEAT_CONFIG)
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            root.insert(KEY_HEARTBEAT_CONFIG.into(), cfg);
        }
        if let Some(prompt) = settings.get_string(KEY_HEARTBEAT_PROMPT) {
            root.insert(KEY_HEARTBEAT_PROMPT.into(), Value::String(prompt));
        }
        if let Some(log) = settings
            .get_string(KEY_HEARTBEAT_LOG)
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            root.insert(KEY_HEARTBEAT_LOG.into(), log);
        }
    }

    if sections.contains(&ImportSection::Tools) {
        let mut overrides = Map::new();
        for key in settings.raw().keys() {
            if let Some(tool_id) = key.strip_prefix(KEY_TOOL_PREFIX)
                && let Some(val) = settings.raw().get_bool(&key)
            {
                overrides.insert(tool_id.to_string(), Value::Bool(val));
            }
        }
        root.insert("tool_overrides".into(), Value::Object(overrides));
    }

    if sections.contains(&ImportSection::Mcp) {
        let servers = settings.mcp_servers();
        root.insert(KEY_MCP_SERVERS.into(), serde_json::to_value(servers)?);
    }

    if sections.contains(&ImportSection::Email) {
        portable::export_mail(settings, &mut root)?;
    }
    if sections.contains(&ImportSection::Conversations)
        && let Some(store) = db
    {
        let convs = store.list_conversations()?;
        let mut rows = serde_json::to_value(convs)?;
        portable::convert_chats(&mut rows, true);
        root.insert("conversations".into(), rows);
    }

    Ok(Value::Object(root))
}

pub fn import_from_json(
    settings: &AppSettings,
    db: Option<&ConversationStore>,
    payload: &Value,
    sections: &BTreeSet<ImportSection>,
) -> Result<usize, DbError> {
    apply_import(settings, db, payload, sections, None)
}

const ROSTER_KEYS: [&str; 2] = [KEY_CONFIGURED_SERVICES, KEY_CURRENT_SERVICE_ID];

fn apply_import(
    settings: &AppSettings,
    db: Option<&ConversationStore>,
    payload: &Value,
    sections: &BTreeSet<ImportSection>,
    planned_roster: Option<&gestu_crypto::SettingsBatch>,
) -> Result<usize, DbError> {
    let Some(obj) = payload.as_object() else {
        return Ok(0);
    };
    let mut applied = 0usize;

    if sections.contains(&ImportSection::Services) {
        let mut changes = gestu_crypto::SettingsBatch::default();
        let rows = portable::instances(&payload["instance_settings"])?;
        let mut keys = ROSTER_KEYS.map(str::to_owned).to_vec();
        for id in rows.keys() {
            keys.push(format!("instance_{id}_api_key"));
            keys.push(format!("instance_{id}_base_url"));
        }
        let previous = settings.raw().snapshot(&keys);
        // Validate the plan here, then use the same snapshot in the atomic commit
        // below to catch any further changes while preparing the provider fields.
        if let Some(planned) = planned_roster
            && ROSTER_KEYS
                .iter()
                .any(|key| planned.string(key) != previous.string(key))
        {
            return Err(DbError::Migration(
                "Providers changed during import. Try again.".into(),
            ));
        }
        if let Some(id) = obj.get(KEY_CURRENT_SERVICE_ID).and_then(Value::as_str) {
            changes.put_string(KEY_CURRENT_SERVICE_ID, id);
        }
        if let Some(arr) = obj.get(KEY_CONFIGURED_SERVICES) {
            changes.put_string(KEY_CONFIGURED_SERVICES, &arr.to_string());
        }
        if !rows.is_empty() {
            for (id, val) in rows {
                let Some(fields) = val.as_object() else {
                    continue;
                };
                let old_key = previous
                    .string(&format!("instance_{id}_api_key"))
                    .unwrap_or_default();
                let old_base = previous
                    .string(&format!("instance_{id}_base_url"))
                    .unwrap_or_default();
                let key = fields.get("api_key").and_then(Value::as_str);
                let base = fields.get("base_url").and_then(Value::as_str);
                if (key.is_none() && !old_key.is_empty() && base.is_some_and(|v| v != old_base))
                    || (base.is_none() && !old_base.is_empty() && key.is_some_and(|v| v != old_key))
                {
                    return Err(DbError::Migration(
                        "The provider backup is missing its key or endpoint.".into(),
                    ));
                }
                for field in [
                    "api_key",
                    "model_id",
                    "base_url",
                    "custom_model_id",
                    "thinking_mode",
                ] {
                    if let Some(v) = fields.get(field).and_then(Value::as_str) {
                        changes.put_string(&format!("instance_{id}_{field}"), v);
                    }
                }
                if let Some(v) = fields.get("use_custom_model").and_then(Value::as_bool) {
                    changes.put_bool(&format!("instance_{id}_use_custom_model"), v);
                }
                if let Some(v) = fields.get("enabled").and_then(Value::as_bool) {
                    changes.put_bool(&format!("service_instance_enabled_{id}"), v);
                }
            }
        }
        if !settings.raw().commit(&previous, &changes) {
            return Err(DbError::Migration(
                "Could not save imported providers.".into(),
            ));
        }
        applied += 1;
    }

    if sections.contains(&ImportSection::Soul)
        && let Some(soul) = obj.get(KEY_SOUL).and_then(Value::as_str)
    {
        settings.set_soul_text(soul);
        applied += 1;
    }

    if sections.contains(&ImportSection::Memory) {
        if let Some(enabled) = obj.get(KEY_MEMORY_ENABLED).and_then(Value::as_bool) {
            settings.set_memory_enabled(enabled);
        }
        if let Some(writes_enabled) = obj.get(KEY_MEMORY_WRITES_ENABLED).and_then(Value::as_bool) {
            settings.set_memory_writes_enabled(writes_enabled);
        }
        if let Some(mems) = obj.get(KEY_AGENT_MEMORIES) {
            settings.put_string(KEY_AGENT_MEMORIES, &mems.to_string());
        }
        applied += 1;
    }

    if sections.contains(&ImportSection::Scheduling) {
        if let Some(enabled) = obj.get(KEY_SCHEDULING_ENABLED).and_then(Value::as_bool) {
            settings.set_scheduling_enabled(enabled);
        }
        if let Some(tasks) = obj.get(KEY_SCHEDULED_TASKS) {
            settings.put_string(KEY_SCHEDULED_TASKS, &tasks.to_string());
        }
        applied += 1;
    }

    if sections.contains(&ImportSection::Heartbeat) {
        if let Some(cfg) = obj.get(KEY_HEARTBEAT_CONFIG) {
            settings.put_string(KEY_HEARTBEAT_CONFIG, &cfg.to_string());
        }
        if let Some(prompt) = obj.get(KEY_HEARTBEAT_PROMPT).and_then(Value::as_str) {
            settings.put_string(KEY_HEARTBEAT_PROMPT, prompt);
        }
        if let Some(log) = obj.get(KEY_HEARTBEAT_LOG) {
            settings.put_string(KEY_HEARTBEAT_LOG, &log.to_string());
        }
        applied += 1;
    }

    if sections.contains(&ImportSection::Tools)
        && let Some(overrides) = obj.get("tool_overrides").and_then(Value::as_object)
    {
        for (tool_id, val) in overrides {
            if let Some(b) = val.as_bool() {
                settings.set_tool_enabled(tool_id, b);
            }
        }
        applied += 1;
    }

    if sections.contains(&ImportSection::Mcp)
        && let Some(mcp) = obj.get(KEY_MCP_SERVERS)
    {
        settings.put_string(KEY_MCP_SERVERS, &mcp.to_string());
        applied += 1;
    }

    if sections.contains(&ImportSection::Email) && obj.contains_key("email_accounts") {
        portable::import_mail(settings, payload)?;
        applied += 1;
    }
    if sections.contains(&ImportSection::Conversations)
        && let Some(store) = db
        && let Some(convs_val) = obj.get("conversations")
    {
        let mut rows = convs_val.clone();
        portable::convert_chats(&mut rows, false);
        let convs: Vec<Conversation> = serde_json::from_value(rows)?;
        for conv in &convs {
            store.upsert_conversation(conv)?;
        }
        applied += 1;
    }

    Ok(applied)
}
