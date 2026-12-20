use super::*;
use gestu_crypto::{DpapiSettings, InMemorySettings};
use gestu_storage::memory::{MAX_MEMORY_ENTRIES, MemoryConsentQueueStore};
use std::sync::Arc;

const GENERAL: MemoryCategory = MemoryCategory::General;
fn setup() -> (AppSettings, MemoryStore) {
    let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
    (settings.clone(), MemoryStore::new(settings))
}

#[test]
fn confirmation_never_evicts_or_rewrites_other_facts() {
    let (s, m) = setup();
    let first = m.store("Format", "original", GENERAL, None);
    let second = m.store("Other", "second", GENERAL, None);
    assert!(
        m.keep_project_fact(None, "Format", "new", GENERAL, "project")
            .is_err()
    );
    assert!(
        m.keep_project_fact(Some(&first), "Format", "second", GENERAL, "project")
            .is_err()
    );
    let updated = m
        .keep_project_fact(
            Some(&first),
            "Format",
            "new",
            MemoryCategory::Preference,
            "project",
        )
        .unwrap();
    assert_eq!(updated.created_at, first.created_at);
    assert_eq!(updated.hit_count, first.hit_count);
    assert!(
        m.keep_project_fact(Some(&first), "Format", "stale", GENERAL, "project")
            .is_err()
    );
    let queued = MemoryConsentQueueStore::new(s);
    queued.enqueue("Queued", "hold", GENERAL).unwrap();
    for (k, v) in [("Queued", "other"), ("unique", "hold")] {
        assert!(m.keep_project_fact(None, k, v, GENERAL, "project").is_err());
    }
    assert_eq!(m.get_all_memories(), [updated, second]);
    for n in 2..MAX_MEMORY_ENTRIES - 1 {
        m.store(&format!("key-{n}"), &format!("value-{n}"), GENERAL, None);
    }
    assert!(
        m.keep_project_fact(None, "blocked", "keep", GENERAL, "project")
            .is_err()
    );
    assert!(m.get_evicted_memories().is_empty());
    assert_eq!(queued.list().len(), 1);
}

#[test]
fn checked_commit_respects_privacy_invalid_storage_and_edits() {
    let (s, m) = setup();
    let keep = || m.keep_project_fact(None, "ok", "content", GENERAL, "fixture");
    s.set_total_privacy_mode(true);
    assert!(keep().is_err());
    s.set_total_privacy_mode(false);
    s.set_memory_enabled(false);
    assert!(keep().is_err());
    s.set_memory_enabled(true);
    assert!(
        m.keep_project_fact(None, "ok", &"😀".repeat(101), GENERAL, "fixture")
            .is_err()
    );
    s.set_pending_memory_consent_queue_json("incomplete");
    assert!(keep().is_err());
    assert_eq!(s.pending_memory_consent_queue_json(), "incomplete");
    assert!(s.raw().compare_and_set_string(CACHE, None, "A"));
    assert!(!s.raw().compare_and_set_string(CACHE, None, "B"));
    assert!(s.raw().compare_and_set_string(CACHE, Some("A"), "C"));
    assert!(!s.raw().compare_and_set_string(CACHE, Some("A"), "B"));
    assert_eq!(s.get_string(CACHE).unwrap(), "C");
}

#[test]
fn partial_updates_cannot_be_saved_as_complete() {
    let project = Uuid::new_v4().to_string();
    let fact = Fact {
        id: Uuid::new_v4().to_string(),
        device: "Android".into(),
        key: "format".into(),
        text: "film".into(),
        category: GENERAL,
    };
    let data = || Delta {
        project_id: project.clone(),
        name: "Print".into(),
        cursor: 2,
        state: hash("checkpoint"),
        membership: membership(&project, std::slice::from_ref(&fact)),
        changes: vec![fact.clone()],
        published: None,
    };
    assert!(data().merge(&Uuid::new_v4().to_string(), None).is_err());
    let mut bad = data();
    bad.changes.clear();
    assert!(bad.merge(&project, None).is_err());
    let mut bad = data();
    bad.changes.push(fact.clone());
    assert!(bad.merge(&project, None).is_err());
    let mut bad = data();
    bad.published = Some(vec![Uuid::new_v4().to_string()]);
    assert!(bad.merge(&project, None).is_err());
    let old = data().merge(&project, None).unwrap();
    let mut next = data();
    next.changes.clear();
    next.cursor = 3;
    next.membership = membership(&project, &[]);
    next.published = Some(vec![]);
    assert!(next.merge(&project, Some(&old)).unwrap().facts.is_empty());
    assert_eq!(old.facts, [fact]);
}

// Invoked only by fixtures/windows-persistent.cjs. Each call is a new process.
// Stdin keeps the synthetic host grant out of command lines and test logs.
#[tokio::test]
#[ignore = "needs a disposable C++ host and test-owned profile"]
async fn persistent_peer() {
    use std::io::{self, Write};
    let request: Value = serde_json::from_reader(io::stdin()).unwrap();
    let folder = Uuid::parse_str(request["profile"].as_str().unwrap()).unwrap();
    let profile = std::env::temp_dir().join(format!("gestu-pm-test-{folder}"));
    let code = request["code"].as_str().unwrap();
    let mode = request["mode"].as_str().unwrap();
    let settings = AppSettings::new(Arc::new(DpapiSettings::open(&profile).unwrap()));
    let store = MemoryStore::new(settings.clone());
    let old = settings.get_string(CACHE);
    let connection = Peer::connect(code, settings.clone()).await;
    if mode == "deny" {
        assert!(connection.is_err());
        assert_eq!(settings.get_string(CACHE), old);
        return;
    }
    let mut peer = connection.unwrap();
    assert_eq!(peer.current.project_id, request["project"]);
    assert!(!settings.get_string(CACHE).unwrap().contains(code));
    let saved = || {
        store
            .get_all_memories()
            .into_iter()
            .find(|e| e.key == "Format")
            .unwrap()
    };
    match mode {
        "save" => {
            assert!(store.get_all_memories().is_empty());
            assert_eq!(peer.current.facts.len(), 1);
            let selected = peer.current.facts[0].clone();
            assert_eq!(selected.device, "Android");
            assert_eq!(selected.text, "Format = film");
            store.store("Private", "Excluded personal text", GENERAL, None);
            peer.refresh().await.unwrap();
            peer.apply(&store, &Choice::Keep(selected, None))
                .await
                .unwrap();
            assert_eq!(saved().category, MemoryCategory::Preference);
            assert_eq!(saved().content, "Format = film");
        }
        "resume" | "offer" => {
            assert_eq!(old, settings.get_string(CACHE));
            assert_eq!(store.get_all_memories().len(), 2);
            assert_eq!(saved().content, "Format = film");
            assert!(peer.current.facts[0].matches(&saved()));
            if mode == "offer" {
                let stale = Choice::Offer(saved());
                let edit = store
                    .update_content("Format", "Format = recycled paper")
                    .unwrap();
                peer.refresh().await.unwrap();
                assert!(peer.apply(&store, &stale).await.is_err());
                peer.apply(&store, &Choice::Offer(edit)).await.unwrap();
            }
        }
        "watch" | "revoke" => {
            let previous = peer.current.facts[0].clone();
            println!("WAITING_FOR_PROJECT_EVENT");
            io::stdout().flush().unwrap();
            tokio::time::timeout(Duration::from_secs(20), peer.events.recv())
                .await
                .unwrap()
                .unwrap();
            if mode == "revoke" {
                assert!(peer.refresh().await.is_err());
                assert_eq!(old, settings.get_string(CACHE));
            } else {
                peer.refresh().await.unwrap();
                assert_eq!(peer.current.facts.len(), 1);
                assert_eq!(peer.current.facts[0].text, "Format = recycled paper");
                assert!(
                    peer.apply(&store, &Choice::Keep(previous, Some(saved())))
                        .await
                        .is_err()
                );
                assert_eq!(saved().content, "Format = recycled paper");
            }
        }
        "withdraw" | "other" => {
            assert!(peer.current.facts.is_empty());
            assert_eq!(saved().content, "Format = recycled paper");
            assert_eq!(store.get_all_memories().len(), 2);
        }
        _ => panic!("Unknown fixture operation"),
    }
    assert!(
        !settings
            .get_string(CACHE)
            .unwrap()
            .contains("Excluded personal text")
    );
}
