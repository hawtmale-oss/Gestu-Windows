//! S16: desktop side of the E2E phone relay (see
//! `docs/MOBILE-PAIRING.md` and the Worker `src/relay.ts`).
//!
//! The desktop keeps a static X25519 identity (private key in the
//! DPAPI-backed settings store). Pairing: desktop shows a 6-digit
//! code, registers only its SHA-256 hash + public key; the phone
//! completes pairing by uploading an envelope (ephemeral ECDH to the
//! desktop pubkey) containing the mailbox secret; the desktop claims
//! it by proving code knowledge. After that, both sides exchange
//! sealed JSON commands through their relay inboxes — the relay only
//! ever sees ciphertext and metadata.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use gestu_storage::models::RelayPairing;
use hkdf::Hkdf;
use rand::Rng;
use serde_json::{Value, json};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::state::{AppController, approve_on_ctrl, needs_you_value};
use crate::mobile_server::{gen_code, hash_token};

pub const RELAY_BASE_URL: &str = "https://api.gestu.ca";
const HKDF_INFO: &[u8] = b"gestu-relay-v1";
const CLAIM_POLL_SECS: u64 = 5;
const CLAIM_POLLS: u32 = 60;
/// S54: 5s (was 20s) — approve round-trips were visibly spinning for up
/// to two poll cycles; 12 tiny KV reads/min is negligible load.
const INBOX_POLL_SECS: u64 = 5;

fn relay_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(format!("Gestu/{} (Windows; relay)", env!("CARGO_PKG_VERSION")))
        .build()
        .unwrap_or_default()
}

fn identity_keys(ctrl: &AppController) -> Result<([u8; 32], String), String> {
    let priv_hex = match ctrl.settings.relay_privkey() {
        Some(h) => h,
        None => {
            let mut bytes = [0u8; 32];
            rand::rng().fill_bytes(&mut bytes);
            let hex = hex::encode(bytes);
            ctrl.settings.set_relay_privkey(&hex);
            hex
        }
    };
    let raw = hex::decode(&priv_hex).map_err(|_| "stored relay identity is corrupt".to_string())?;
    if raw.len() != 32 {
        return Err("stored relay identity is corrupt".into());
    }
    let mut priv_bytes = [0u8; 32];
    priv_bytes.copy_from_slice(&raw);
    let secret = StaticSecret::from(priv_bytes);
    let pub_b64 = B64.encode(PublicKey::from(&secret).to_bytes());
    Ok((priv_bytes, pub_b64))
}

fn session_key(shared: &[u8; 32]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(None, shared);
    let mut key = [0u8; 32];
    let _ = hk.expand(HKDF_INFO, &mut key);
    key
}

/// Seal `plaintext` to a recipient X25519 public key (base64).
/// Envelope = b64(ephemeral_pubkey ‖ nonce(12) ‖ ciphertext+tag).
pub fn seal_to(recipient_pubkey_b64: &str, plaintext: &[u8]) -> Result<String, String> {
    let pk_raw = B64
        .decode(recipient_pubkey_b64)
        .map_err(|_| "invalid recipient public key".to_string())?;
    if pk_raw.len() != 32 {
        return Err("invalid recipient public key".into());
    }
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&pk_raw);
    let mut eph_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut eph_bytes);
    let eph_secret = StaticSecret::from(eph_bytes);
    let shared = eph_secret
        .diffie_hellman(&PublicKey::from(pk))
        .to_bytes();
    if shared == [0u8; 32] {
        return Err("invalid recipient public key (low-order point)".into());
    }
    let key = session_key(&shared);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "cipher init failed".to_string())?;
    let mut nonce = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce);
    let nonce_ref = Nonce::try_from(nonce.as_slice()).map_err(|_| "nonce failed".to_string())?;
    let ct = cipher
        .encrypt(&nonce_ref, plaintext)
        .map_err(|_| "encrypt failed".to_string())?;
    let mut envelope = Vec::with_capacity(32 + 12 + ct.len());
    envelope.extend_from_slice(&PublicKey::from(&eph_secret).to_bytes());
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&ct);
    Ok(B64.encode(envelope))
}

/// Open an envelope sealed to our static private key.
pub fn open_from(priv_bytes: &[u8; 32], envelope_b64: &str) -> Result<Vec<u8>, String> {
    let raw = B64
        .decode(envelope_b64)
        .map_err(|_| "invalid envelope encoding".to_string())?;
    if raw.len() < 32 + 12 + 16 {
        return Err("envelope too short".into());
    }
    let (eph_pub, rest) = raw.split_at(32);
    let (nonce, ct) = rest.split_at(12);
    let mut eph = [0u8; 32];
    eph.copy_from_slice(eph_pub);
    let shared = StaticSecret::from(*priv_bytes)
        .diffie_hellman(&PublicKey::from(eph))
        .to_bytes();
    if shared == [0u8; 32] {
        return Err("invalid envelope (low-order point)".into());
    }
    let key = session_key(&shared);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "cipher init failed".to_string())?;
    let nonce_ref = Nonce::try_from(nonce).map_err(|_| "nonce failed".to_string())?;
    cipher
        .decrypt(&nonce_ref, ct)
        .map_err(|_| "decrypt failed".to_string())
}

/// Parsed + decrypted claim payload (phone -> desktop pairing).
#[derive(Debug, PartialEq)]
pub struct ClaimData {
    pub device_id: String,
    pub secret: String,
    pub phone_pubkey: String,
    pub phone_name: String,
}

/// Parse a `/relay/pair/claim` response and open its envelope.
/// `None` on any malformed/mismatched step (caller keeps polling).
pub fn parse_claim(v: &Value, priv_bytes: &[u8; 32]) -> Option<ClaimData> {
    let envelope = v.get("envelope_b64").and_then(|x| x.as_str())?;
    let opened = open_from(priv_bytes, envelope).ok()?;
    let payload: Value = serde_json::from_slice(&opened).ok()?;
    Some(ClaimData {
        device_id: payload.get("device_id")?.as_str()?.to_string(),
        secret: payload.get("secret")?.as_str()?.to_string(),
        phone_pubkey: v
            .get("phone_pubkey")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string(),
        phone_name: v
            .get("phone_name")
            .and_then(|x| x.as_str())
            .unwrap_or("Phone")
            .to_string(),
    })
}

/// Start relay pairing: registers the code hash + pubkey, spawns the
/// claim poller, and returns the 6-digit code for display. On phone
/// completion the claim poller stores the pairing and starts the
/// inbox poller.
pub async fn start_relay_pairing(ctrl: &Arc<AppController>) -> Result<String, String> {
    let (priv_bytes, pub_b64) = identity_keys(ctrl)?;
    let code = gen_code();
    let code_hash = hash_token(&code);
    let desktop_id = uuid::Uuid::new_v4().to_string();
    let resp = relay_client()
        .post(format!("{RELAY_BASE_URL}/relay/pair/start"))
        .json(&json!({
            "desktop_id": desktop_id,
            "desktop_pubkey": pub_b64,
            "code_hash": code_hash,
        }))
        .send()
        .await
        .map_err(|e| format!("Couldn't reach the relay: {e}"))?;
    if !resp.status().is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(relay_error(&text, "Couldn't start relay pairing. Please try again."));
    }
    let ctrl_claim = ctrl.clone();
    let code_for_poll = code.clone();
    ctrl.runtime.spawn(async move {
        let client = relay_client();
        for _ in 0..CLAIM_POLLS {
            tokio::time::sleep(Duration::from_secs(CLAIM_POLL_SECS)).await;
            let Ok(resp) = client
                .post(format!("{RELAY_BASE_URL}/relay/pair/claim"))
                .json(&json!({ "code": code_for_poll }))
                .send()
                .await
            else {
                continue;
            };
            if resp.status().as_u16() == 404 {
                continue;
            }
            if !resp.status().is_success() {
                continue;
            }
            let Ok(v) = resp.json::<Value>().await else { continue };
            let Some(claim) = parse_claim(&v, &priv_bytes) else {
                tracing::warn!("relay claim envelope did not decrypt");
                continue;
            };
            let phone_name = claim.phone_name.clone();
            let secret = claim.secret.clone();
            ctrl_claim.settings.set_relay_pairing(&RelayPairing {
                device_id: claim.device_id,
                secret: claim.secret,
                phone_pubkey_b64: claim.phone_pubkey,
                phone_name: claim.phone_name,
            });
            ctrl_claim
                .settings
                .add_paired_device_with_transport(&phone_name, &hash_token(&secret), "relay");
            let _ = ctrl_claim.ui_tx.send(crate::state::UiNotification::Refresh);
            start_relay_poller(&ctrl_claim);
            break;
        }
    });
    Ok(code)
}

fn relay_error(body: &str, fallback: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| fallback.to_string())
}

async fn relay_send(
    client: &reqwest::Client,
    secret: &str,
    device_id: &str,
    to: &str,
    envelope_b64: &str,
) -> Result<(), String> {
    let resp = client
        .post(format!("{RELAY_BASE_URL}/relay/send"))
        .bearer_auth(secret)
        .json(&json!({ "device_id": device_id, "to": to, "envelope_b64": envelope_b64 }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(format!("relay send HTTP {}", resp.status()))
    }
}

/// Handle one decrypted relay command; returns an optional reply payload.
fn handle_relay_command(ctrl: &AppController, payload: &Value) -> Option<Value> {
    match payload.get("type").and_then(|t| t.as_str()) {
        Some("approve") => {
            let gate = payload.get("gate").and_then(|x| x.as_str()).unwrap_or("");
            let id = payload.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
            let approved = payload.get("approve").and_then(|x| x.as_bool()).unwrap_or(false);
            // S54: plan edits from the phone (amended title/steps).
            let edited_steps: Vec<String> = payload
                .get("edited_steps")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.as_str().map(|s| s.trim().to_string()))
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if gate == "plan" && approved && !edited_steps.is_empty() {
                let edited_title = payload
                    .get("edited_title")
                    .and_then(|x| x.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        ctrl.gates
                            .plan
                            .pending_requests()
                            .iter()
                            .find(|r| r.id == id)
                            .map(|r| r.title.clone())
                            .unwrap_or_default()
                    });
                let resolved =
                    ctrl.gates.plan.resolve_edited(id, edited_title, edited_steps);
                return Some(json!({ "type": "approve_result", "resolved": resolved }));
            }
            match approve_on_ctrl(ctrl, gate, id, approved) {
                Ok(resolved) => Some(json!({ "type": "approve_result", "resolved": resolved })),
                Err(e) => Some(json!({ "type": "approve_result", "error": e })),
            }
        }
        Some("needs_you") => Some(json!({
            "type": "needs_you_result",
            "payload": needs_you_value(ctrl),
        })),
        other => {
            tracing::warn!("relay: unknown command type {:?}", other);
            None
        }
    }
}

/// Pending-queue keys present in `current` but not in `prev`, sorted for
/// determinism. The poller fires a phone push exactly when this is
/// non-empty (edge-triggered: a persisting approval must not re-notify
/// every poll cycle). Keys are `(kind, id)` — kind copied out of
/// `PendingQueueEntry.kind: &'static str`.
fn new_pending_keys(
    prev: &HashSet<(String, u64)>,
    current: &HashSet<(String, u64)>,
) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = current.difference(prev).cloned().collect();
    out.sort();
    out
}

/// Start the relay inbox poller (idempotent per controller).
pub fn start_relay_poller(ctrl: &Arc<AppController>) {
    use std::sync::atomic::Ordering;
    if ctrl
        .relay_poller_running
        .swap(true, Ordering::SeqCst)
    {
        return;
    }
    let ctrl_poll = ctrl.clone();
    ctrl.runtime.spawn(async move {
        let client = relay_client();
        let mut prev_pending: HashSet<(String, u64)> = HashSet::new();
        loop {
            tokio::time::sleep(Duration::from_secs(INBOX_POLL_SECS)).await;
            let Some(pairing) = ctrl_poll.settings.relay_pairing() else {
                break;
            };
            let Ok((priv_bytes, _)) = identity_keys(&ctrl_poll) else { break };
            let inbox = client
                .get(format!(
                    "{RELAY_BASE_URL}/relay/inbox?device_id={}&to=desktop",
                    pairing.device_id
                ))
                .bearer_auth(&pairing.secret)
                .send()
                .await;
            // Inbox handling is best-effort per cycle: a failed fetch/parse falls
            // through to the push-notify check below (pending_queue() is local and
            // infallible) instead of skipping it. The one exception is 401, which
            // breaks out before notify, exactly as before.
            if let Ok(resp) = inbox {
                if resp.status().as_u16() == 401 {
                    // Revoked server-side: forget the pairing locally and stop.
                    tracing::warn!("relay: device revoked server-side; clearing local pairing");
                    ctrl_poll.settings.clear_relay_pairing();
                    break;
                }
                if resp.status().is_success() {
                    if let Ok(v) = resp.json::<Value>().await {
                        if let Some(messages) = v.get("messages").and_then(|m| m.as_array()) {
                            let mut ack_ids: Vec<String> = Vec::new();
                            for msg in messages {
                                let Some(id) = msg.get("id").and_then(|x| x.as_str()) else { continue };
                                let Some(envelope) = msg.get("envelope_b64").and_then(|x| x.as_str()) else { continue };
                                match open_from(&priv_bytes, envelope) {
                                    Ok(opened) => {
                                        if let Ok(payload) = serde_json::from_slice::<Value>(&opened) {
                                            if let Some(reply) = handle_relay_command(&ctrl_poll, &payload) {
                                                if let Ok(reply_bytes) =
                                                    serde_json::to_vec(&reply)
                                                {
                                                    if let Ok(sealed) =
                                                        seal_to(&pairing.phone_pubkey_b64, &reply_bytes)
                                                    {
                                                        let _ = relay_send(
                                                            &client,
                                                            &pairing.secret,
                                                            &pairing.device_id,
                                                            "phone",
                                                            &sealed,
                                                        )
                                                        .await;
                                                    }
                                                }
                                            }
                                        }
                                        ack_ids.push(id.to_string());
                                    }
                                    Err(e) => {
                                        // Poison envelope: ack it away so it cannot loop forever.
                                        tracing::warn!("relay: undecryptable message dropped: {e}");
                                        ack_ids.push(id.to_string());
                                    }
                                }
                            }
                            if !ack_ids.is_empty() {
                                let _ = client
                                    .post(format!("{RELAY_BASE_URL}/relay/ack"))
                                    .bearer_auth(&pairing.secret)
                                    .json(&json!({ "device_id": pairing.device_id, "ids": ack_ids }))
                                    .send()
                                    .await;
                            }
                        }
                    }
                }
            }
            // Edge-triggered phone push: notify only when a pending approval
            // appears that was not in last cycle's snapshot. Best-effort and
            // inline — a failed notify (including a non-configured relay, which
            // answers 200 delivered:false) must never break the poll loop.
            // prev_pending updates every cycle this point is reached, so a
            // persisting approval notifies once, and a resolved-then-reappearing
            // one (new id) notifies again.
            let current_pending: HashSet<(String, u64)> = ctrl_poll
                .gates
                .pending_queue()
                .iter()
                .map(|entry| (entry.kind.to_string(), entry.id))
                .collect();
            if !new_pending_keys(&prev_pending, &current_pending).is_empty() {
                match client
                    .post(format!("{RELAY_BASE_URL}/relay/push/notify"))
                    .bearer_auth(&pairing.secret)
                    .json(&json!({ "device_id": pairing.device_id }))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => {}
                    Ok(resp) => {
                        tracing::warn!("relay: push notify HTTP {}", resp.status());
                    }
                    Err(e) => {
                        tracing::warn!("relay: push notify failed: {e}");
                    }
                }
            }
            prev_pending = current_pending;
        }
        ctrl_poll
            .relay_poller_running
            .store(false, Ordering::SeqCst);
    });
}

/// Revoke a relay pairing server-side (desktop-initiated).
pub async fn revoke_relay(pairing: &RelayPairing) -> Result<(), String> {
    let resp = relay_client()
        .post(format!("{RELAY_BASE_URL}/relay/revoke"))
        .bearer_auth(&pairing.secret)
        .json(&json!({ "device_id": pairing.device_id }))
        .send()
        .await
        .map_err(|e| format!("relay revoke failed: {e}"))?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(format!("relay revoke HTTP {}", resp.status()))
    }
}

/// Entry point used by the controller at startup (no-op unless paired).
pub fn start_relay_poller_if_paired(ctrl: &Arc<AppController>) {
    if ctrl.settings.relay_pairing().is_some() {
        start_relay_poller(ctrl);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_identity() -> ([u8; 32], String) {
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        let secret = StaticSecret::from(bytes);
        (bytes, B64.encode(PublicKey::from(&secret).to_bytes()))
    }

    #[test]
    fn parse_claim_round_trip_and_rejections() {
        let (priv_bytes, pub_b64) = make_identity();
        let payload = json!({ "secret": "s3cr3t", "device_id": "dev-1" });
        let envelope = seal_to(&pub_b64, &serde_json::to_vec(&payload).unwrap()).unwrap();
        let claim_json = json!({
            "envelope_b64": envelope,
            "phone_pubkey": "pk-b64",
            "phone_name": "Pixel",
        });
        let claim = parse_claim(&claim_json, &priv_bytes).expect("claim parses");
        assert_eq!(claim.device_id, "dev-1");
        assert_eq!(claim.secret, "s3cr3t");
        assert_eq!(claim.phone_pubkey, "pk-b64");
        assert_eq!(claim.phone_name, "Pixel");
        // Wrong key, missing envelope, malformed payload all reject.
        let (other_priv, _) = make_identity();
        assert!(parse_claim(&claim_json, &other_priv).is_none());
        assert!(parse_claim(&json!({}), &priv_bytes).is_none());
        let bad_env = seal_to(&pub_b64, b"{}").unwrap();
        assert!(parse_claim(&json!({ "envelope_b64": bad_env }), &priv_bytes).is_none());
    }

    #[test]
    fn low_order_points_are_rejected() {
        // All-zero X25519 public key is a low-order point: DH output is
        // all-zero, which would make the session key publicly derivable.
        let zero_pub_b64 = B64.encode([0u8; 32]);
        let err = seal_to(&zero_pub_b64, b"x").unwrap_err();
        assert!(err.contains("low-order"), "seal must reject: {err}");
        // Forged envelope with a low-order ephemeral public key.
        let (priv_bytes, _) = make_identity();
        let mut forged = Vec::new();
        forged.extend_from_slice(&[0u8; 32]); // ephemeral pubkey = low-order
        forged.extend_from_slice(&[1u8; 12]); // nonce
        forged.extend_from_slice(&[2u8; 16]); // ciphertext (garbage)
        let err = open_from(&priv_bytes, &B64.encode(forged)).unwrap_err();
        assert!(err.contains("low-order"), "open must reject: {err}");
    }

    #[test]
    fn seal_open_round_trip_and_tamper_fails() {
        let (priv_bytes, pub_b64) = make_identity();
        let envelope = seal_to(&pub_b64, b"hello relay").expect("seal");
        assert_eq!(open_from(&priv_bytes, &envelope).unwrap(), b"hello relay");
        // Wrong key fails.
        let (other_priv, _) = make_identity();
        assert!(open_from(&other_priv, &envelope).is_err());
        // Tampered envelope fails.
        let mut raw = B64.decode(&envelope).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xff;
        assert!(open_from(&priv_bytes, &B64.encode(raw)).is_err());
        // Garbage fails.
        assert!(open_from(&priv_bytes, "!!!not-base64!!!").is_err());
        assert!(open_from(&priv_bytes, &B64.encode(b"short")).is_err());
        assert!(seal_to("not-base64!!", b"x").is_err());
        assert!(seal_to(&B64.encode(b"short"), b"x").is_err());
    }

    fn keys(items: &[(&str, u64)]) -> HashSet<(String, u64)> {
        items.iter().map(|(k, id)| (k.to_string(), *id)).collect()
    }

    #[test]
    fn new_pending_keys_empty_prev_returns_all_current_sorted() {
        let prev = HashSet::new();
        let current = keys(&[("plan", 2), ("action", 1), ("plan", 1)]);
        assert_eq!(
            new_pending_keys(&prev, &current),
            vec![
                ("action".to_string(), 1),
                ("plan".to_string(), 1),
                ("plan".to_string(), 2),
            ]
        );
    }

    #[test]
    fn new_pending_keys_unchanged_is_empty() {
        let set = keys(&[("plan", 1), ("root", 7)]);
        assert!(new_pending_keys(&set, &set).is_empty());
        assert!(new_pending_keys(&HashSet::new(), &HashSet::new()).is_empty());
    }

    #[test]
    fn new_pending_keys_resolved_items_drop_and_only_new_surface() {
        let prev = keys(&[("plan", 1), ("action", 3)]);
        // ("plan",1) resolved, ("action",3) persists, ("root",9) is new.
        let current = keys(&[("action", 3), ("root", 9)]);
        assert_eq!(
            new_pending_keys(&prev, &current),
            vec![("root".to_string(), 9)]
        );
        // Everything resolved: nothing new, prev will simply be replaced.
        assert!(new_pending_keys(&prev, &HashSet::new()).is_empty());
    }
}
