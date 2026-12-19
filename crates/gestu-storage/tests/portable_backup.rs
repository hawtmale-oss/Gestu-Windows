use gestu_crypto::InMemorySettings;
use gestu_storage::{
    db::ConversationStore,
    import_export::{ImportSection, export_to_json, import_from_json, merge_from_json},
    settings::AppSettings,
};
use serde_json::json;
use std::sync::Arc;

#[test]
fn merge_preserves_desktop_provider_and_disables_new_automation() {
    let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
    let sections = ImportSection::ALL.iter().copied().collect();
    let local = json!({
        "current_service_id":"p",
        "configured_services":[{"instanceId":"p","serviceId":"p"}],
        "instance_settings":{"p":{"api_key":"local"}},
        "mcp_servers":[{"id":"one","name":"Desktop","isEnabled":true}]
    });
    import_from_json(&settings, None, &local, &sections).unwrap();
    let local = export_to_json(&settings, None, &sections).unwrap();
    let incoming = json!({
        "version":1,"current_service_id":"other",
        "configured_services":[{"instanceId":"p","serviceId":"p"}],
        "instance_settings":[{"instanceId":"p","api_key":"incoming"}],
        "mcp_servers":[{"id":"one","name":"Conflict"},{"id":"two","name":"New","isEnabled":true}],
        "scheduled_tasks":[{"id":"x","description":"test","prompt":"test",
            "scheduledAtEpochMs":0,"createdAtEpochMs":0,"cron":"* * * * *","status":"PENDING"}],
        "email_accounts":[{"id":"a","email":"test@example.com","displayName":"Test",
            "imapHost":"imap.example.com","smtpHost":"smtp.example.com","useStartTls":false}],
        "email_passwords":{"a":"example"}
    });
    assert_eq!(
        merge_from_json(&settings, None, &incoming, &sections).unwrap(),
        4
    );
    assert_eq!(
        merge_from_json(&settings, None, &incoming, &sections).unwrap(),
        0
    );
    let result = export_to_json(&settings, None, &sections).unwrap();
    assert_eq!(result["current_service_id"], "p");
    assert_eq!(result["instance_settings"][0]["api_key"], "local");
    assert_eq!(result["instance_settings"][1]["api_key"], "incoming");
    assert_eq!(result["instance_settings"][1]["enabled"], false);
    assert_eq!(result["mcp_servers"][0], local["mcp_servers"][0]);
    assert_eq!(result["mcp_servers"][1]["isEnabled"], false);
    assert_eq!(result["scheduled_tasks"][0]["status"], "COMPLETED");
    assert_eq!(result["email_passwords"], incoming["email_passwords"]);
    assert_eq!(result["email_accounts"][0]["useStartTls"], false);
    assert!(result["email_accounts"][0].get("password").is_none());
}

#[test]
fn chat_round_trip_preserves_windows_history_and_android_file_fields() {
    let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
    let sections = [ImportSection::Conversations].into();
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let path = dir.join("test.db");
    let db = ConversationStore::open(&path, &"a1".repeat(32)).unwrap();
    let mut incoming = json!({"conversations":[{"id":"chat","createdAt":1,"updatedAt":2,
        "messages":[{"id":"m","role":"assistant","content":"original",
         "createdFiles":[{"guestPath":"/root/result.txt","name":"result.txt"}],
         "stat":{"messageId":"m","providerId":"test","inputTokens":1,"outputTokens":2,"durationMs":3,"timestampEpochMs":4}}]}]});
    assert_eq!(
        merge_from_json(&settings, Some(&db), &incoming, &sections).unwrap(),
        1
    );
    incoming["conversations"][0]["messages"][0]["content"] = json!("replacement");
    assert_eq!(
        merge_from_json(&settings, Some(&db), &incoming, &sections).unwrap(),
        0
    );
    let result = export_to_json(&settings, Some(&db), &sections).unwrap();
    let msg = &result["conversations"][0]["messages"][0];
    assert_eq!(msg["content"], "original");
    assert_eq!(msg["createdFiles"][0]["guestPath"], "/root/result.txt");
    assert_eq!(msg["stat"]["providerId"], "test");
    assert_eq!(msg["stat"]["messageId"], "m");
    drop(db);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
