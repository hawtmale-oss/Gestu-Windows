use super::*;
use crate::email::EmailAccountConfig;
use crate::models::{McpServerConfig, MemoryEntry, ScheduledTask, ServiceInstance};
use std::collections::BTreeMap;

fn invalid(reason: &str) -> DbError {
    DbError::Migration(format!("Invalid Gestu backup. {reason}"))
}

fn required<'a>(v: &'a Value, field: &str) -> Result<&'a str, DbError> {
    v[field]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid("An entry has no identifier."))
}

pub(super) fn instances(v: &Value) -> Result<BTreeMap<String, Value>, DbError> {
    let mut out = BTreeMap::new();
    match v {
        Value::Array(rows) => {
            for row in rows {
                let id = required(row, "instanceId")?.to_string();
                if out.insert(id, row.clone()).is_some() {
                    return Err(invalid("Duplicate provider ID."));
                }
            }
        }
        Value::Object(map) => {
            for (id, row) in map {
                if !row.is_object() || id.is_empty() {
                    return Err(invalid("Malformed provider."));
                }
                let mut row = row.clone();
                row["instanceId"] = json!(id);
                out.insert(id.clone(), row);
            }
        }
        Value::Null => {}
        _ => return Err(invalid("Malformed provider settings.")),
    }
    Ok(out)
}

pub(super) fn convert_chats(rows: &mut Value, exporting: bool) {
    for chat in rows.as_array_mut().into_iter().flatten() {
        for m in chat["messages"].as_array_mut().into_iter().flatten() {
            let id = m["id"].clone();
            if let Some(stat) = m.get_mut("stat").and_then(Value::as_object_mut) {
                if exporting {
                    stat.insert("messageId".into(), id);
                    stat.insert(
                        "providerId".into(),
                        stat.get("serviceId").cloned().unwrap_or(json!("")),
                    );
                    if let Some(rate) = stat.get("tokensPerSecond").cloned() {
                        stat.insert("decodeTokensPerSecond".into(), rate);
                    }
                } else {
                    if let Some(provider) = stat.get("providerId").cloned() {
                        stat.entry("serviceId").or_insert(provider);
                    }
                    if let Some(rate) = stat.get("decodeTokensPerSecond").cloned() {
                        stat.entry("tokensPerSecond").or_insert(rate);
                    }
                }
            }
            for f in m
                .get_mut("createdFiles")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if exporting {
                    if let Some(path) = f["path"].as_str().map(str::to_owned) {
                        f["name"] = json!(path.rsplit(['/', '\\']).next().unwrap_or(&path));
                        f["guestPath"] = json!(path);
                    }
                } else if f.get("path").is_none() && f["guestPath"].is_string() {
                    f["path"] = f["guestPath"].clone();
                }
            }
            if !exporting {
                for a in m
                    .get_mut("attachments")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    if let Some(obj) = a.as_object_mut() {
                        obj.entry("data").or_insert(json!(""));
                    }
                }
            }
        }
    }
}

fn mail(settings: &AppSettings) -> Result<Vec<EmailAccountConfig>, DbError> {
    let raw = settings.email_accounts_json();
    if raw.trim().is_empty() {
        Ok(vec![])
    } else {
        Ok(serde_json::from_str(&raw)?)
    }
}

pub(super) fn export_mail(s: &AppSettings, root: &mut Map<String, Value>) -> Result<(), DbError> {
    let mut accounts = vec![];
    let mut secrets = Map::new();
    for a in mail(s)? {
        let mut row = serde_json::to_value(&a)?;
        row.as_object_mut().unwrap().remove("password");
        row["displayName"] = json!(a.label);
        row["useStartTls"] = json!(a.smtp_use_starttls);
        accounts.push(row);
        if !a.password.is_empty() {
            secrets.insert(a.id, json!(a.password));
        }
    }
    root.insert("email_accounts".into(), Value::Array(accounts));
    root.insert("email_passwords".into(), Value::Object(secrets));
    Ok(())
}

fn decode_mail(data: &Value) -> Result<Vec<EmailAccountConfig>, DbError> {
    let mut accounts = vec![];
    for row in data["email_accounts"]
        .as_array()
        .ok_or_else(|| invalid("Expected email accounts."))?
    {
        let id = required(row, "id")?;
        let address = required(row, "email")?;
        let mut v = row.clone();
        let obj = v.as_object_mut().unwrap();
        obj.entry("imapPort").or_insert(json!(993));
        obj.entry("smtpPort").or_insert(json!(587));
        obj.entry("label")
            .or_insert_with(|| json!(row["displayName"].as_str().unwrap_or("")));
        obj.entry("smtpUseStarttls")
            .or_insert_with(|| json!(row["useStartTls"].as_bool().unwrap_or(true)));
        if row["username"].as_str().is_none_or(str::is_empty) {
            obj.insert("username".into(), json!(address));
        }
        obj.insert(
            "password".into(),
            json!(data["email_passwords"][id].as_str().unwrap_or("")),
        );
        accounts.push(serde_json::from_value(v)?);
    }
    Ok(accounts)
}
pub(super) fn import_mail(s: &AppSettings, data: &Value) -> Result<(), DbError> {
    s.set_email_accounts_json(&serde_json::to_string(&decode_mail(data)?)?);
    Ok(())
}

fn merge_services(
    settings: &AppSettings,
    roster: &gestu_crypto::SettingsBatch,
    src: &Value,
    patch: &mut Value,
) -> Result<(), DbError> {
    let Some(rows) = src.get(KEY_CONFIGURED_SERVICES) else {
        return Ok(());
    };
    let current = crate::settings::snapshot_instances(roster)
        .ok_or_else(|| DbError::Migration("Could not read the saved providers.".into()))?;
    let mut services = current.clone();
    let old = export_to_json(settings, None, &[ImportSection::Services].into())?;
    let mut stored = instances(&old["instance_settings"])?;
    let fields = instances(&src["instance_settings"])?;
    let mut additions = vec![];
    for item in rows
        .as_array()
        .ok_or_else(|| invalid("Expected a list of providers."))?
    {
        let mut instance: ServiceInstance = if let Some(id) = item.as_str() {
            ServiceInstance {
                instance_id: id.to_string(),
                service_id: id.to_string(),
            }
        } else {
            serde_json::from_value(item.clone())?
        };
        let id = instance.instance_id.clone();
        if id.trim().is_empty() || instance.service_id.trim().is_empty() {
            return Err(invalid("Empty service identifier."));
        }
        let mut details = fields.get(&id).cloned().unwrap_or(json!({}));
        let is_match = |existing: &ServiceInstance| {
            (existing.instance_id == id
                || existing
                    .instance_id
                    .strip_prefix(&format!("{id}_import"))
                    .is_some_and(|n| n.parse::<u32>().is_ok()))
                && existing.service_id == instance.service_id
                && stored.get(&existing.instance_id).is_some_and(|v| {
                    [
                        "api_key",
                        "model_id",
                        "base_url",
                        "custom_model_id",
                        "use_custom_model",
                        "thinking_mode",
                    ]
                    .iter()
                    .all(|&k| {
                        details
                            .get(k)
                            .is_none_or(|val| val == &v[k] || val.as_str() == Some(""))
                    })
                })
        };
        if services.iter().any(is_match) {
            continue;
        }
        if services.iter().any(|x| x.instance_id == id) {
            let mut i = 1;
            while services
                .iter()
                .any(|x| x.instance_id == format!("{id}_import{i}"))
            {
                i += 1;
            }
            instance.instance_id = format!("{id}_import{i}");
            details["enabled"] = json!(false);
        }
        details["instanceId"] = json!(instance.instance_id);
        stored.insert(instance.instance_id.clone(), details.clone());
        additions.push(details);
        services.push(instance);
    }
    if services.len() != current.len() {
        if current.is_empty() && src[KEY_CURRENT_SERVICE_ID].is_string() {
            patch[KEY_CURRENT_SERVICE_ID] = src[KEY_CURRENT_SERVICE_ID].clone();
        }
        patch[KEY_CONFIGURED_SERVICES] = serde_json::to_value(services)?;
        patch["instance_settings"] = Value::Array(additions);
    }
    Ok(())
}

/// Add new data without replacing local entries, switching the active provider,
/// or starting automations from the other device.
pub fn merge_from_json(
    settings: &AppSettings,
    db: Option<&ConversationStore>,
    src: &Value,
    sections: &BTreeSet<ImportSection>,
) -> Result<usize, DbError> {
    merge_with_chat_import(settings, src, sections, |incoming| {
        let Some(store) = db else { return Ok(false) };
        let mut rows = incoming.clone();
        convert_chats(&mut rows, false);
        let chats: Vec<Conversation> = serde_json::from_value(rows)?;
        if chats.iter().any(|c| c.id.trim().is_empty()) {
            return Err(invalid("Empty chat ID."));
        }
        Ok(store.insert_missing_chats(&chats)? > 0)
    })
}

fn merge_with_chat_import(
    settings: &AppSettings,
    src: &Value,
    sections: &BTreeSet<ImportSection>,
    import_chats: impl FnOnce(&Value) -> Result<bool, DbError>,
) -> Result<usize, DbError> {
    if !src.is_object() || src["encrypted"] == true || src.get("version").is_some_and(|v| v != 1) {
        return Err(invalid("Open a supported, decrypted settings file."));
    }
    let mut patch = json!({});
    let mut apply = BTreeSet::new();
    let has = |sec| sections.contains(&sec);
    let planned_roster = has(ImportSection::Services)
        .then(|| settings.raw().snapshot(&ROSTER_KEYS.map(str::to_owned)));
    if let Some(roster) = &planned_roster {
        merge_services(settings, roster, src, &mut patch)?;
        if patch.get(KEY_CONFIGURED_SERVICES).is_some() {
            apply.insert(ImportSection::Services);
        }
    }
    for (sec, key) in [
        (ImportSection::Soul, KEY_SOUL),
        (ImportSection::Memory, KEY_MEMORY_ENABLED),
        (ImportSection::Memory, KEY_MEMORY_WRITES_ENABLED),
        (ImportSection::Scheduling, KEY_SCHEDULING_ENABLED),
        (ImportSection::Heartbeat, KEY_HEARTBEAT_PROMPT),
        (ImportSection::Heartbeat, KEY_HEARTBEAT_CONFIG),
    ] {
        if has(sec)
            && !settings.raw().has_key(key)
            && let Some(v) = src.get(key)
        {
            patch[key] = v.clone();
            if key == KEY_HEARTBEAT_CONFIG && patch[key].is_object() {
                patch[key]["enabled"] = json!(false);
            }
            apply.insert(sec);
        }
    }
    for (sec, key, id) in [
        (ImportSection::Memory, KEY_AGENT_MEMORIES, "key"),
        (ImportSection::Scheduling, KEY_SCHEDULED_TASKS, "id"),
        (
            ImportSection::Heartbeat,
            KEY_HEARTBEAT_LOG,
            "timestampEpochMs",
        ),
        (ImportSection::Mcp, KEY_MCP_SERVERS, "id"),
    ] {
        if !has(sec) || src.get(key).is_none() {
            continue;
        }
        let mut rows: Vec<Value> = match settings.get_string(key) {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str(&raw)?,
            _ => vec![],
        };
        let initial = rows.len();
        for item in src[key]
            .as_array()
            .ok_or_else(|| invalid("Expected a list of records."))?
        {
            if !item[id].is_number() {
                required(item, id)?;
            }
            if rows.iter().any(|old| old[id] == item[id]) {
                continue;
            }
            let mut v = item.clone();
            match sec {
                ImportSection::Scheduling => {
                    // Legacy desktop builds only know PENDING and COMPLETED.
                    v["status"] = json!("COMPLETED");
                    v["runningSinceEpochMs"] = json!(0);
                    serde_json::from_value::<ScheduledTask>(v.clone())?;
                }
                ImportSection::Mcp => {
                    v["isEnabled"] = json!(false);
                    serde_json::from_value::<McpServerConfig>(v.clone())?;
                }
                ImportSection::Memory => {
                    serde_json::from_value::<MemoryEntry>(v.clone())?;
                }
                _ => {}
            }
            rows.push(v);
        }
        if rows.len() > initial {
            patch[key] = Value::Array(rows);
            apply.insert(sec);
        }
    }
    if has(ImportSection::Tools)
        && let Some(map) = src["tool_overrides"].as_object()
    {
        for (key, v) in map {
            if v.is_boolean() && !settings.raw().has_key(&format!("{KEY_TOOL_PREFIX}{key}")) {
                patch["tool_overrides"][key] = v.clone();
                apply.insert(ImportSection::Tools);
            }
        }
    }
    let mut email = None;
    if has(ImportSection::Email) && src.get("email_accounts").is_some() {
        let mut rows = mail(settings)?;
        let initial = rows.len();
        for mut account in decode_mail(src)? {
            if rows
                .iter()
                .any(|r| r.id == account.id || r.email.eq_ignore_ascii_case(&account.email))
            {
                continue;
            }
            if initial > 0 {
                account.is_default = false;
            }
            rows.push(account);
        }
        if rows.len() > initial {
            email = Some(serde_json::to_string(&rows)?);
        }
    }
    let added_chats = if has(ImportSection::Conversations)
        && let Some(incoming) = src.get("conversations")
    {
        import_chats(incoming)?
    } else {
        false
    };
    let count = apply_import(settings, None, &patch, &apply, planned_roster.as_ref())?;
    let added_email = email.is_some();
    if let Some(raw) = email {
        settings.set_email_accounts_json(&raw);
    }
    Ok(count + usize::from(added_chats) + usize::from(added_email))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestu_crypto::InMemorySettings;
    use std::sync::Arc;

    fn concurrent_merge(save: impl FnOnce(&AppSettings)) -> AppSettings {
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let src = json!({
            (KEY_CONFIGURED_SERVICES): ["incoming"],
            (KEY_CURRENT_SERVICE_ID): "incoming",
            "instance_settings": [{"instanceId":"incoming", "api_key":"backup", "base_url":"https://backup.invalid"}],
            "conversations": [],
        });
        let sections = [ImportSection::Services, ImportSection::Conversations].into();
        let result = merge_with_chat_import(&settings, &src, &sections, |_| {
            // Planning has finished. A local change lands during the chat import.
            save(&settings);
            Ok(true)
        });
        assert!(matches!(result, Err(DbError::Migration(_))));
        settings
    }

    fn save_local(settings: &AppSettings, id: &str) {
        let row = ServiceInstance {
            instance_id: id.into(),
            service_id: "openai".into(),
        };
        let snapshot = settings.instance_snapshot(id);
        assert!(snapshot.save(
            settings,
            &row,
            true,
            "local",
            "model",
            "https://local.invalid"
        ));
    }

    #[test]
    fn concurrent_merge_preserves_a_new_local_provider() {
        let settings = concurrent_merge(|settings| save_local(settings, "local"));
        assert_eq!(
            settings.configured_service_instances()[0].instance_id,
            "local"
        );
        assert_eq!(settings.current_service_id(), "local");
        assert!(settings.instance_api_key("incoming").is_empty());
    }

    #[test]
    fn concurrent_merge_preserves_local_credentials_on_id_collision() {
        let settings = concurrent_merge(|settings| {
            save_local(settings, "incoming");
            settings.remove(KEY_CURRENT_SERVICE_ID); // Only the roster changed.
        });
        assert_eq!(
            settings.configured_service_instances()[0].service_id,
            "openai"
        );
        assert_eq!(settings.instance_api_key("incoming"), "local");
        assert_eq!(
            settings.instance_base_url("incoming"),
            "https://local.invalid"
        );
    }

    #[test]
    fn concurrent_merge_preserves_a_changed_selection() {
        let settings = concurrent_merge(|settings| settings.set_current_service_id("local"));
        assert_eq!(settings.current_service_id(), "local");
        assert!(settings.configured_service_instances().is_empty());
    }
}
