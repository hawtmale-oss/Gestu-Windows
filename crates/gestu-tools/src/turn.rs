//! Originating composer evidence for the current, attended turn only.
use std::future::Future;

use std::cell::Cell;

struct Evidence {
    text: String,
    started_at_ms: i64,
    claimed: Cell<bool>,
}

tokio::task_local! {
    static EVIDENCE: Option<Evidence>;
}

/// The caller supplies only a freshly submitted plain composer message. Scope the entire
/// engine turn so retries and parallel tool calls cannot claim separate reminders.
/// Spawned jobs do not inherit task-local values.
pub async fn with_user_text<F: Future>(text: Option<String>, work: F) -> F::Output {
    let evidence = text.filter(|s| !s.trim().is_empty()).map(|text| Evidence {
        text,
        started_at_ms: chrono::Utc::now().timestamp_millis(),
        claimed: Cell::new(false),
    });
    EVIDENCE.scope(evidence, work).await
}

pub(crate) fn user_text() -> Option<String> {
    EVIDENCE
        .try_with(|e| e.as_ref().map(|v| v.text.clone()))
        .ok()
        .flatten()
}

pub(crate) fn started_at_ms() -> Option<i64> {
    EVIDENCE
        .try_with(|e| e.as_ref().map(|v| v.started_at_ms))
        .ok()
        .flatten()
}

pub(crate) fn claim_commitment() -> bool {
    EVIDENCE
        .try_with(|e| e.as_ref().is_some_and(|v| !v.claimed.replace(true)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn consent_parity_isolates_turn_contexts_and_child_tasks() {
        assert!(user_text().is_none());
        assert!(!claim_commitment());
        let (a, b) = tokio::join!(
            with_user_text(Some("first".into()), async {
                tokio::task::yield_now().await;
                assert_eq!(user_text().as_deref(), Some("first"));
                assert!(started_at_ms().is_some());
                tokio::spawn(async {
                    assert!(user_text().is_none());
                    assert!(!claim_commitment());
                })
                .await
                .unwrap();
                assert!(claim_commitment());
                claim_commitment()
            }),
            with_user_text(Some("second".into()), async {
                assert_eq!(user_text().as_deref(), Some("second"));
                assert!(claim_commitment());
                claim_commitment()
            })
        );
        assert!(!a && !b);
        assert!(user_text().is_none());
        with_user_text(None, async {
            assert!(!claim_commitment());
        })
        .await;
    }
}
