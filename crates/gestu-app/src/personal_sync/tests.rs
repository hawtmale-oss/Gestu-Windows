use super::*;
use gestu_crypto::InMemorySettings;
use gestu_storage::{memory::DailyMemoryLogStore, models::MemoryCategory};
use std::{path::PathBuf, sync::Arc};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn relay_size(body: &Value) -> usize {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use x25519_dalek::{PublicKey, StaticSecret};
    let private = [7u8; 32];
    let public = STANDARD.encode(PublicKey::from(&StaticSecret::from(private)).to_bytes());
    let encoded = serde_json::to_vec(&json!({"type":"personal_sync_result","v":1,
        "request":"test-1","body":body}))
    .unwrap();
    let envelope = crate::relay_client::seal_to(&public, &encoded).unwrap();
    assert!(envelope.len() <= 16384);
    assert_eq!(
        crate::relay_client::open_from(&private, &envelope).unwrap(),
        encoded
    );
    envelope.len()
}

fn msg(id: &str, role: &str, text: &str) -> PersistedMessage {
    serde_json::from_value(json!({"id":id,"role":role,"content":text,"timestampEpochMs":200}))
        .unwrap()
}
struct Phone {
    db: ConversationStore,
    settings: AppSettings,
    memory: MemoryStore,
    peer: RelayPairing,
    chat: String,
    fact: String,
    _file: Temp,
}
impl Phone {
    fn new() -> Self {
        let file = Temp(std::env::temp_dir().join(format!("gestu-sync-{}.db", fresh())));
        let db = ConversationStore::open(&file.0, &"12".repeat(32)).unwrap();
        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let peer = RelayPairing {
            device_id: fresh(),
            secret: fresh(),
            phone_name: "Fixture".into(),
            phone_pubkey_b64: fresh(),
        };
        settings.add_paired_device_with_transport("Fixture", &hash_token(&peer.secret), "relay");
        settings.set_relay_pairing(&peer);
        let memory = MemoryStore::new(settings.clone());
        let fact = memory.store("theme", "navy", MemoryCategory::Preference, None);
        memory.store("private", "unshared memory", MemoryCategory::General, None);
        DailyMemoryLogStore::new(settings.clone()).append("private journal", &[], None);
        let mut conv = Conversation::new("local-id", "Trip", 100);
        conv.messages = vec![
            msg("one", "user", "hello"),
            msg("two", "assistant", "world"),
        ];
        conv.pinned_notes = "private pins".into();
        db.upsert_conversation(&conv).unwrap();
        db.upsert_conversation(&Conversation::new("hidden", "hidden chat", 200))
            .unwrap();
        let mut policy = Policy {
            binding: binding(&settings, &peer).unwrap(),
            generation: fresh(),
            ..Default::default()
        };
        let chat = fresh();
        let key = fresh();
        policy
            .selected
            .insert(chat.clone(), Selection::chat(&conv).unwrap());
        policy.selected.insert(key.clone(), Selection::fact(&fact));
        policy.save(&settings).unwrap();
        Self {
            db,
            settings,
            memory,
            peer,
            chat,
            fact: key,
            _file: file,
        }
    }
    fn stores(&self) -> Stores<'_> {
        Stores {
            settings: &self.settings,
            db: &self.db,
            memory: &self.memory,
            ui: None,
        }
    }
    fn policy(&self) -> Policy {
        Policy::load(&self.settings).unwrap().unwrap()
    }
    fn raw(&self, body: Value) -> Option<Value> {
        let req = json!({"type":"personal_sync","v":1,"request":"test-1","body":body});
        dispatch(self.stores(), &self.peer, &req)
    }
    fn call(&self, body: Value) -> Value {
        let reply = self.raw(body).expect("eligible");
        assert!(reply.to_string().len() <= delta::MAX_BYTES);
        reply["body"].clone()
    }
    fn pull(&self, stream: &str, cursor: &str) -> Value {
        self.call(json!({"op":"pull","stream":stream,"cursor":cursor}))
    }
    fn change(&self, share: &str, message: Option<&str>, base: &Value, edit: Value) -> Value {
        json!({"op":"change","change":{"id":Uuid::new_v4(),"share":share,"base":base,"message":message,"edit":edit}})
    }
    fn conv(&self) -> Conversation {
        self.db.get_conversation("local-id").unwrap().unwrap()
    }
}
fn row<'a>(response: &'a Value, id: &str) -> &'a Value {
    response["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .unwrap()
}
fn rev(response: &Value, id: &str) -> Value {
    row(response, id)["rev"].clone()
}
fn cursor(response: &Value) -> &str {
    response["cursor"].as_str().unwrap()
}

#[test]
fn off_by_default_rebind_expiry_privacy_and_revocation_fail_closed() {
    let f = Phone::new();
    let req = json!({"op":"pull"});
    assert!(f.raw(req.clone()).is_some());
    f.settings.set_total_privacy_mode(true);
    assert!(f.raw(req.clone()).is_none());
    f.settings.set_total_privacy_mode(false);
    let mut list = f.settings.paired_devices();
    list[0].expires_at_epoch_ms = Some(0);
    f.settings.set_paired_devices(&list);
    assert!(f.raw(req.clone()).is_none());
    list[0].expires_at_epoch_ms = None;
    list[0].transport = "lan".into();
    f.settings.set_paired_devices(&list);
    assert!(f.raw(req.clone()).is_none());
    list[0].transport = "relay".into();
    list[0].id = fresh();
    f.settings.set_paired_devices(&list);
    assert!(f.raw(req.clone()).is_none());
    f.settings.revoke_paired_device(&list[0].id);
    assert!(f.raw(req.clone()).is_none());
    disconnect(&f.settings);
    f.settings
        .add_paired_device_with_transport("Fixture", &hash_token(&f.peer.secret), "relay");
    assert!(f.raw(req).is_none());
}

#[test]
fn catalog_is_selective_and_only_visible_text_leaves_windows() {
    let f = Phone::new();
    let mut c = f.conv();
    c.messages.push(msg("tool", "tool", "private output"));
    let mut thought = msg("r", "assistant", "private thought");
    thought.is_thinking = true;
    c.messages.push(thought);
    c.messages[1].reasoning_content = Some("private reasoning".into());
    c.messages[0].data = Some("private bytes".into());
    f.db.upsert_conversation(&c).unwrap();
    let index = f.pull(INDEX, "");
    assert_eq!(index["rows"].as_array().unwrap().len(), 2);
    assert_eq!(row(&index, &f.fact)["text"], "navy");
    assert_eq!(row(&index, &f.chat)["text"], "Trip");
    let body = f.pull(&f.chat, "");
    assert_eq!(body["rows"].as_array().unwrap().len(), 2);
    assert_eq!(row(&body, "two")["editable"], false);
    for secret in [
        "hello", "world", "private", "hidden", "unshared", "local-id",
    ] {
        assert!(!index.to_string().contains(secret));
    }
    assert!(!body.to_string().contains("private"));
    assert_eq!(f.pull("hidden", "")["error"], "unavailable");
    let change = f.change(
        &f.chat,
        Some("one"),
        &rev(&body, "one"),
        json!({"action":"delete"}),
    );
    assert_eq!(f.call(change)["error"], "read_only");
    f.settings.set_memory_enabled(false);
    let next = f.pull(INDEX, cursor(&index));
    assert_eq!(row(&next, &f.fact)["deleted"], true);
    assert_eq!(f.memory.get_all_memories().len(), 2);
}

#[test]
fn one_edit_idle_replay_and_deletion_are_incremental() {
    let f = Phone::new();
    let mut c = f.conv();
    for i in 0..20 {
        c.messages
            .push(msg(&format!("id{i}"), "user", &"a".repeat(210)));
    }
    f.db.upsert_conversation(&c).unwrap();
    let full = f.pull(&f.chat, "");
    assert_eq!(full["more"], false);
    let base = cursor(&full);
    let idle = f.pull(&f.chat, base);
    assert_eq!(idle["rows"], json!([]));
    assert_eq!(cursor(&idle), base);
    c.messages[4].content = "changed".into();
    f.db.upsert_conversation(&c).unwrap();
    let delta = f.pull(&f.chat, base);
    assert_eq!(delta["rows"].as_array().unwrap().len(), 1);
    assert_eq!(delta, f.pull(&f.chat, base));
    assert_eq!(delta["rows"][0]["text"], "changed");
    assert!(delta.to_string().len() * 10 < full.to_string().len());
    println!(
        "wire bytes (sync body) full={} idle={} changed={}",
        full.to_string().len(),
        idle.to_string().len(),
        delta.to_string().len()
    );
    println!(
        "wire bytes (encrypted relay) full={} idle={} changed={}",
        relay_size(&full),
        relay_size(&idle),
        relay_size(&delta)
    );
    c.messages.pop();
    f.db.upsert_conversation(&c).unwrap();
    let gone = f.pull(&f.chat, cursor(&delta));
    assert_eq!(gone["rows"], json!([{"id":"id19","deleted":true}]));
    let index = f.pull(INDEX, "");
    f.db.set_conversation_archived(&c.id, true).unwrap();
    assert_eq!(f.pull(&f.chat, base)["error"], "unavailable");
    assert_eq!(
        row(&f.pull(INDEX, cursor(&index)), &f.chat)["deleted"],
        true
    );
}

#[test]
fn phone_edits_memory_without_touching_daily_log_or_conflicting_pc_edits() {
    let f = Phone::new();
    let initial = f.pull(INDEX, "");
    let update = f.change(
        &f.fact,
        None,
        &rev(&initial, &f.fact),
        json!({"action":"replace","text":"jade"}),
    );
    assert_eq!(f.call(update.clone())["status"], "applied");
    assert_eq!(f.call(update)["status"], "applied");
    let changed = f.pull(INDEX, cursor(&initial));
    assert_eq!(row(&changed, &f.fact)["text"], "jade");
    let pending = f.change(
        &f.fact,
        None,
        &rev(&initial, &f.fact),
        json!({"action":"replace","text":"gold"}),
    );
    for _ in 0..2 {
        assert_eq!(f.call(pending.clone())["status"], "conflict");
    }
    let mut policy = f.policy();
    assert_eq!(policy.conflicts.len(), 1);
    let stores = f.stores();
    let review = stores.review(&policy, &policy.conflicts[0]);
    assert_eq!(review.windows, "jade");
    assert_eq!(review.phone.as_deref(), Some("gold"));
    f.memory.update_content("theme", "rose").unwrap();
    assert_eq!(stores.resolve(&mut policy, &review, true), Err("changed"));
    let latest = stores.review(&policy, &policy.conflicts[0]);
    stores.resolve(&mut policy, &latest, true).unwrap();
    assert_eq!(f.call(pending)["status"], "applied");
    let next = f.pull(INDEX, "");
    assert_eq!(row(&next, &f.fact)["text"], "gold");
    let remove = f.change(
        &f.fact,
        None,
        &rev(&next, &f.fact),
        json!({"action":"delete"}),
    );
    assert_eq!(f.call(remove.clone())["status"], "applied");
    assert_eq!(f.call(remove)["status"], "applied");
    assert_eq!(f.memory.get_all_memories().len(), 1);
    assert_eq!(
        DailyMemoryLogStore::new(f.settings.clone()).get_all()[0].content,
        "private journal"
    );
    f.memory.store(
        "theme",
        "unrelated replacement",
        MemoryCategory::General,
        None,
    );
    assert!(
        !f.pull(INDEX, "")
            .to_string()
            .contains("unrelated replacement")
    );
}

#[test]
fn phone_message_append_edit_delete_and_rename_never_execute_a_turn() {
    let f = Phone::new();
    let first = f.pull(INDEX, "");
    let title = f.change(
        &f.chat,
        None,
        &rev(&first, &f.chat),
        json!({"action":"replace","text":"Road trip"}),
    );
    assert_eq!(f.call(title)["status"], "applied");
    let append = f.change(
        &f.chat,
        None,
        &rev(&first, &f.chat),
        json!({"action":"append","text":"Map"}),
    );
    assert_eq!(f.call(append.clone())["status"], "applied");
    assert_eq!(f.call(append)["status"], "applied");
    let thread = f.pull(&f.chat, "");
    let edit = f.change(
        &f.chat,
        Some("one"),
        &rev(&thread, "one"),
        json!({"action":"replace","text":"New greeting"}),
    );
    assert_eq!(f.call(edit)["status"], "applied");
    let stale = f.change(
        &f.chat,
        Some("one"),
        &rev(&thread, "one"),
        json!({"action":"delete"}),
    );
    assert_eq!(f.call(stale.clone())["status"], "conflict");
    let mut p = f.policy();
    let view = f.stores().review(&p, &p.conflicts[0]);
    f.stores().resolve(&mut p, &view, false).unwrap();
    assert_eq!(f.call(stale)["status"], "kept_pc");
    let delete = f.change(
        &f.chat,
        Some("two"),
        &rev(&thread, "two"),
        json!({"action":"delete"}),
    );
    assert_eq!(f.call(delete)["status"], "applied");
    let c = f.conv();
    assert_eq!(c.messages.len(), 2);
    assert_eq!(c.messages[0].content, "New greeting");
    assert_eq!(c.messages[1].content, "Map");
    assert_eq!(c.messages[1].role, "user");
    assert_eq!(c.pinned_notes, "private pins");
    assert_eq!(c.title, "Road trip");
    let mut newer = c.clone();
    newer.messages[0].content = "changed while applying".into();
    f.db.upsert_conversation(&newer).unwrap();
    assert!(
        !f.db
            .apply_paired_edit(
                &c,
                gestu_storage::db::PairedChatEdit::Message(0, None),
                now()
            )
            .unwrap()
    );
    assert_eq!(f.conv(), newer);
}

#[test]
fn large_record_resumes_with_unicode_and_changed_source() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let f = Phone::new();
    let mut c = f.conv();
    c.messages[0].content = "🌿日".repeat(8000);
    f.db.upsert_conversation(&c).unwrap();
    let first = f.pull(&f.chat, "");
    assert_eq!(first["fragment"]["offset"], 0);
    assert_eq!(first, f.pull(&f.chat, ""));
    let mut page = first;
    let mut data = Vec::new();
    for _ in 0..20 {
        relay_size(&page);
        if let Some(part) = page.get("fragment") {
            assert_eq!(part["offset"], data.len());
            data.extend(STANDARD.decode(part["data"].as_str().unwrap()).unwrap());
        }
        if page["more"] == false {
            break;
        }
        page = f.pull(&f.chat, cursor(&page));
    }
    assert_eq!(page["more"], false);
    assert_eq!(
        serde_json::from_slice::<Value>(&data).unwrap()["text"],
        c.messages[0].content
    );
    assert_eq!(row(&page, "two")["text"], "world");
    assert_eq!(f.pull(&f.chat, "other-generation:12")["reset"], true);
}

#[test]
fn large_row_changed_mid_transfer_starts_again_without_mixing_versions() {
    let f = Phone::new();
    let mut c = f.conv();
    c.messages.truncate(1);
    c.messages[0].content = "a".repeat(18000);
    f.db.upsert_conversation(&c).unwrap();
    let old = f.pull(&f.chat, "");
    c.messages[0].content = "b".repeat(18000);
    f.db.upsert_conversation(&c).unwrap();
    let new = f.pull(&f.chat, cursor(&old));
    assert_eq!(new["fragment"]["offset"], 0);
    assert_ne!(new["fragment"]["seq"], old["fragment"]["seq"]);
    relay_size(&new);
}

#[test]
fn unrelated_message_and_title_changes_merge_independently() {
    let f = Phone::new();
    let before = f.pull(INDEX, "");
    let thread = f.pull(&f.chat, "");
    let mut c = f.conv();
    c.messages.remove(0);
    f.db.upsert_conversation(&c).unwrap();
    let changed = f.pull(INDEX, cursor(&before));
    assert_ne!(
        row(&before, &f.chat)["head"],
        row(&changed, &f.chat)["head"]
    );
    let rename = f.change(
        &f.chat,
        None,
        &rev(&before, &f.chat),
        json!({"action":"replace","text":"Spring trip"}),
    );
    assert_eq!(f.call(rename)["status"], "applied");
    let edit = f.change(
        &f.chat,
        Some("two"),
        &rev(&thread, "two"),
        json!({"action":"replace","text":"updated"}),
    );
    assert_eq!(f.call(edit)["status"], "applied");
    assert_eq!(f.conv().messages[0].content, "updated");
    assert_eq!(f.conv().title, "Spring trip");
}

#[test]
fn deselection_forgets_access_and_bad_input_cannot_mutate() {
    let f = Phone::new();
    let first = f.pull(INDEX, "");
    let mut change = f.change(
        &f.fact,
        None,
        &rev(&first, &f.fact),
        json!({"action":"replace","text":"ignored"}),
    );
    change["body"] = Value::Null;
    assert_eq!(f.call(change)["error"], "invalid");
    let mut p = f.policy();
    let item = p.selected[&f.fact].clone();
    p.select(item, false).unwrap();
    p.save(&f.settings).unwrap();
    let update = f.change(
        &f.fact,
        None,
        &rev(&first, &f.fact),
        json!({"action":"replace","text":"new"}),
    );
    assert_eq!(f.call(update)["error"], "unavailable");
    assert_eq!(
        row(&f.pull(INDEX, cursor(&first)), &f.fact)["deleted"],
        true
    );
    assert!(
        f.memory
            .get_all_memories()
            .iter()
            .any(|m| m.content == "navy")
    );
}
