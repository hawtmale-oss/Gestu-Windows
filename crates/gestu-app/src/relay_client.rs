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

mod job_sync;
pub(crate) mod polling;
use tokio::time::Instant;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use gestu_storage::models::{Project, RelayPairing, SafetyPreset};
use hkdf::Hkdf;
use rand::Rng;
use serde_json::{Value, json};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::mobile_server::{gen_code, hash_token};
use crate::state::{
    AppController, approve_on_ctrl, needs_you_value, pm_chat_history_value, pm_retry_task,
    pm_snapshot_value, pm_task_action, pm_task_result_preview, record_phone_pm_event,
    rename_pm_conversation, send_pm_chat_message, set_pm_turbo, start_pm_task,
    validate_dispatch_prompt,
};

pub const RELAY_BASE_URL: &str = "https://api.gestu.ca";
const HKDF_INFO: &[u8] = b"gestu-relay-v1";
const CLAIM_POLL_SECS: u64 = 5;
const CLAIM_POLLS: u32 = 60;

fn relay_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(format!(
            "Gestu/{} (Windows; relay)",
            env!("CARGO_PKG_VERSION")
        ))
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
    let shared = eph_secret.diffie_hellman(&PublicKey::from(pk)).to_bytes();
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
    if ctrl.settings.total_privacy_mode() {
        return Err("Total Privacy pauses relay pairing.".into());
    }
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
        return Err(relay_error(
            &text,
            "Couldn't start relay pairing. Please try again.",
        ));
    }
    let ctrl_claim = ctrl.clone();
    let code_for_poll = code.clone();
    ctrl.runtime.spawn(async move {
        let client = relay_client();
        for _ in 0..CLAIM_POLLS {
            tokio::time::sleep(Duration::from_secs(CLAIM_POLL_SECS)).await;
            if ctrl_claim.settings.total_privacy_mode() {
                break;
            }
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
            let Ok(v) = resp.json::<Value>().await else {
                continue;
            };
            let Some(claim) = parse_claim(&v, &priv_bytes) else {
                tracing::warn!("relay claim envelope did not decrypt");
                continue;
            };
            if ctrl_claim.settings.total_privacy_mode() {
                break;
            }
            let phone_name = claim.phone_name.clone();
            let secret = claim.secret.clone();
            crate::personal_sync::disconnect(&ctrl_claim.settings);
            ctrl_claim.settings.set_relay_pairing(&RelayPairing {
                device_id: claim.device_id,
                secret: claim.secret,
                phone_pubkey_b64: claim.phone_pubkey,
                phone_name: claim.phone_name,
            });
            ctrl_claim.settings.add_paired_device_with_transport(
                &phone_name,
                &hash_token(&secret),
                "relay",
            );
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
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.as_str())
                .map(|s| s.to_string())
        })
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

/// Title for a phone-created job: the caller's title when given,
/// else the prompt's first line, capped so list rows stay one line.
fn pm_task_title(title: &str, prompt: &str) -> String {
    let explicit = title.trim();
    if !explicit.is_empty() {
        return explicit.chars().take(80).collect();
    }
    let first_line = prompt.trim().lines().next().unwrap_or("").trim();
    let derived: String = first_line.chars().take(60).collect();
    if derived.is_empty() {
        "Dispatch".to_string()
    } else {
        derived
    }
}

fn requested_project(payload: &Value) -> Option<&str> {
    // Preserve presence. An invalid explicit destination must not become the default.
    payload
        .get("project_id")
        .map(|id| id.as_str().unwrap_or_default().trim())
}

/// Only an unspecified destination may default to the first project. A stale
/// explicit selection must never redirect a reviewed draft to a different project.
fn pick_pm_project_id(projects: &[Project], requested: Option<&str>) -> Option<String> {
    match requested {
        Some("") => None,
        Some(id) => projects.iter().find(|p| p.id == id),
        None => projects.first(),
    }
    .map(|p| p.id.clone())
}

/// Handle one decrypted relay command; returns an optional reply payload.
fn handle_relay_command(
    ctrl: &Arc<AppController>,
    payload: &Value,
    sync: &mut job_sync::JobSync,
    pairing: &RelayPairing,
    message_id: &str,
) -> Option<Value> {
    match payload.get("type").and_then(|t| t.as_str()) {
        Some("personal_sync") => crate::personal_sync::handle(ctrl, pairing, payload),
        Some("approve") => {
            let gate = payload.get("gate").and_then(|x| x.as_str()).unwrap_or("");
            let id = payload.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
            let approved = payload
                .get("approve")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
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
                    ctrl.gates
                        .plan
                        .resolve_edited(id, edited_title.clone(), edited_steps);
                if resolved {
                    record_phone_pm_event(
                        ctrl,
                        format!("[Phone] Approved edited plan '{edited_title}'."),
                    );
                }
                return Some(json!({ "type": "approve_result", "resolved": resolved }));
            }
            let summary = ctrl
                .gates
                .pending_queue()
                .iter()
                .find(|e| e.kind == gate && e.id == id)
                .map(|e| e.summary.clone())
                .unwrap_or_else(|| format!("{gate} #{id}"));
            match approve_on_ctrl(ctrl, gate, id, approved) {
                Ok(resolved) => {
                    if resolved {
                        record_phone_pm_event(
                            ctrl,
                            format!(
                                "[Phone] {}: {summary}",
                                if approved { "Approved" } else { "Denied" }
                            ),
                        );
                    }
                    Some(json!({ "type": "approve_result", "resolved": resolved }))
                }
                Err(e) => Some(json!({ "type": "approve_result", "error": e })),
            }
        }
        Some("needs_you") => {
            let mut reply = json!({
                "type": "needs_you_result",
                "payload": needs_you_value(ctrl),
            });
            if let Some(base) = payload.get("jobs").and_then(Value::as_str) {
                sync.append(ctrl, base, &mut reply);
            }
            Some(reply)
        }
        Some("pm_snapshot") if payload.get("job_sync") == Some(&json!(1)) => {
            Some(sync.open(pm_snapshot_value(ctrl)))
        }
        Some("pm_snapshot_page") => Some(sync.page(payload)),
        Some("pm_snapshot") => Some(json!({
            "type": "pm_snapshot_result",
            "payload": pm_snapshot_value(ctrl),
        })),
        Some("pm_chat_history") => Some(json!({
            "type": "pm_chat_history_result",
            "payload": pm_chat_history_value(
                ctrl,
                payload.get("conversation_id").and_then(|x| x.as_str()),
            ),
        })),
        Some("pm_chat") => {
            let text = payload.get("text").and_then(|x| x.as_str()).unwrap_or("");
            let conversation_id = payload
                .get("conversation_id")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            match send_pm_chat_message(ctrl, conversation_id, text.to_string()) {
                Ok(()) => Some(json!({ "type": "pm_chat_result", "ok": true })),
                Err(e) => Some(json!({ "type": "pm_chat_result", "error": e })),
            }
        }
        Some("pm_new_task") => {
            let prompt = payload.get("prompt").and_then(|x| x.as_str()).unwrap_or("");
            let title_raw = payload.get("title").and_then(|x| x.as_str()).unwrap_or("");
            match validate_dispatch_prompt(prompt) {
                Err(e) => Some(json!({ "type": "pm_new_task_result", "error": e })),
                Ok(prompt) => {
                    let projects = ctrl
                        .conversations_db
                        .list_projects(false)
                        .unwrap_or_default();
                    let requested = requested_project(payload);
                    match pick_pm_project_id(&projects, requested) {
                        None if requested.is_some() => Some(json!({
                            "type": "pm_new_task_result",
                            "error": "The selected project is no longer available. Refresh and choose a project.",
                        })),
                        None => Some(json!({
                            "type": "pm_new_task_result",
                            "error": "No projects on your computer yet. Create one in Gestu on the PC first, then try again.",
                        })),
                        Some(project_id) => {
                            let title = pm_task_title(title_raw, prompt);
                            let preset = payload
                                .get("preset")
                                .and_then(|x| x.as_str())
                                .filter(|s| !s.trim().is_empty())
                                .map(SafetyPreset::from_name);
                            match start_pm_task(
                                ctrl,
                                &project_id,
                                &title,
                                prompt,
                                preset,
                                Some((&pairing.device_id, message_id)),
                            ) {
                                Ok((task_id, created)) => {
                                    if created {
                                        let project_name = projects
                                            .iter()
                                            .find(|p| p.id == project_id)
                                            .map(|p| p.name.clone())
                                            .unwrap_or_else(|| project_id.clone());
                                        record_phone_pm_event(
                                            ctrl,
                                            format!(
                                                "[Phone] Started job '{title}' in {project_name}."
                                            ),
                                        );
                                    }
                                    Some(json!({
                                        "type": "pm_new_task_result",
                                        "task_id": task_id,
                                        "project_id": project_id,
                                    }))
                                }
                                Err(e) => Some(json!({ "type": "pm_new_task_result", "error": e })),
                            }
                        }
                    }
                }
            }
        }
        Some("pm_retry_task") => {
            let task_id = payload
                .get("task_id")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let preset = payload
                .get("preset")
                .and_then(|x| x.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(SafetyPreset::from_name);
            match pm_retry_task(
                ctrl,
                task_id,
                preset,
                Some((&pairing.device_id, message_id)),
            ) {
                Ok((new_id, created)) => {
                    if created {
                        let orig_title = ctrl
                            .conversations_db
                            .get_work_task(task_id)
                            .ok()
                            .flatten()
                            .map(|t| t.title)
                            .unwrap_or_else(|| task_id.to_string());
                        record_phone_pm_event(
                            ctrl,
                            format!("[Phone] Retried job '{orig_title}' with write access."),
                        );
                    }
                    Some(json!({
                        "type": "pm_retry_task_result",
                        "task_id": task_id,
                        "new_task_id": new_id,
                    }))
                }
                Err(e) => Some(json!({ "type": "pm_retry_task_result", "error": e })),
            }
        }
        Some("pm_task_action") => {
            let task_id = payload
                .get("task_id")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let action = payload.get("action").and_then(|x| x.as_str()).unwrap_or("");
            match pm_task_action(ctrl, task_id, action) {
                Ok(()) => Some(json!({
                    "type": "pm_task_action_result",
                    "task_id": task_id,
                    "ok": true,
                })),
                Err(e) => Some(json!({ "type": "pm_task_action_result", "error": e })),
            }
        }
        Some("pm_rename_conversation") => {
            let conversation_id = payload
                .get("conversation_id")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let title = payload.get("title").and_then(|x| x.as_str()).unwrap_or("");
            match rename_pm_conversation(ctrl, conversation_id, title) {
                Ok(new_title) => Some(json!({
                    "type": "pm_rename_result",
                    "conversation_id": conversation_id,
                    "title": new_title,
                })),
                Err(e) => Some(json!({
                    "type": "pm_rename_result",
                    "error": e,
                })),
            }
        }
        Some("pm_set_turbo") => match payload.get("enabled").and_then(|x| x.as_bool()) {
            Some(enabled) => {
                let turbo = set_pm_turbo(ctrl, enabled);
                record_phone_pm_event(
                    ctrl,
                    format!(
                        "[Phone] Turbo mode turned {}.",
                        if turbo { "ON" } else { "OFF" }
                    ),
                );
                Some(json!({
                    "type": "pm_turbo_result",
                    "turbo": turbo,
                }))
            }
            None => Some(json!({
                "type": "pm_turbo_result",
                "error": "Missing enabled flag.",
            })),
        },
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

/// A single relay task owns all HTTP checks. Gate changes, pairing and
/// explicit UI actions can wake it without starting a second poller.
pub fn start_relay_poller(ctrl: &Arc<AppController>) {
    use std::sync::atomic::Ordering;
    if ctrl.relay_poller_running.swap(true, Ordering::SeqCst) {
        ctrl.relay_control.request();
        return;
    }
    let runtime = ctrl.runtime.handle().clone();
    let ctrl = ctrl.clone();
    runtime.spawn(async move {
        let client = relay_client();
        let control = &ctrl.relay_control;
        let mut prev_pending = HashSet::new();
        let mut jobs = job_sync::JobSync::default();
        let mut device = String::new();
        let mut schedule = polling::Schedule::new(Instant::now());
        let mut restart_if_repaired = true;
        while let Some(pairing) = ctrl.settings.relay_pairing() {
            if ctrl.settings.total_privacy_mode() {
                control.publish(Duration::ZERO);
                control.wait(None).await;
                schedule.activate(Instant::now());
                continue;
            }
            if device != pairing.device_id {
                device.clone_from(&pairing.device_id);
                prev_pending.clear();
                jobs.bind(&device);
                schedule = polling::Schedule::new(Instant::now());
            }
            if let Some(delay) = schedule.cooldown(Instant::now()) {
                control.wait(Some(delay)).await;
                continue;
            }
            let Ok((priv_bytes, _)) = identity_keys(&ctrl) else {
                restart_if_repaired = false;
                break;
            };
            let outcome = poll_inbox(
                &ctrl,
                &client,
                &pairing,
                &priv_bytes,
                &mut jobs,
                &mut schedule,
            )
            .await;
            if ctrl.settings.relay_pairing().as_ref() != Some(&pairing) {
                continue;
            }
            if matches!(outcome, Inbox::Revoked) {
                crate::personal_sync::disconnect(&ctrl.settings);
                ctrl.settings.clear_relay_pairing();
                // A failed settings write must not immediately retry revoked credentials.
                restart_if_repaired = ctrl.settings.relay_pairing().as_ref() != Some(&pairing);
                let _ = ctrl.ui_tx.send(crate::state::UiNotification::Refresh);
                break;
            }
            if ctrl.settings.total_privacy_mode() {
                continue;
            }
            let limited = matches!(outcome, Inbox::Limited);
            schedule.result(matches!(outcome, Inbox::Ok), limited, Instant::now());
            let pending: HashSet<(String, u64)> = ctrl
                .gates
                .pending_queue()
                .iter()
                .map(|entry| (entry.kind.to_string(), entry.id))
                .collect();
            if !limited {
                if !new_pending_keys(&prev_pending, &pending).is_empty() {
                    schedule.activate(Instant::now());
                    notify_phone(&client, &pairing).await;
                }
                prev_pending = pending;
                // Both periodic endpoints follow the same cadence. Never run
                // bot jobs for a phone revoked during the inbox or push call.
                if !current_pair(&ctrl, &pairing) {
                    continue;
                }
                if drain_bot_queue(&ctrl, &client, &pairing).await {
                    schedule.activate(Instant::now());
                }
            }
            let delay = schedule.delay(
                Instant::now(),
                !prev_pending.is_empty(),
                polling::responsive(&ctrl.settings, &device),
            );
            if control.publish(delay) {
                let _ = ctrl.ui_tx.send(crate::state::UiNotification::Refresh);
            }
            if control.wait(Some(delay)).await {
                schedule.activate(Instant::now());
            }
        }
        control.publish(Duration::ZERO);
        ctrl.relay_poller_running.store(false, Ordering::SeqCst);
        // A claim can finish between the last settings read and releasing
        // the running guard. Hand it to a new task in that case.
        if restart_if_repaired && ctrl.settings.relay_pairing().is_some() {
            start_relay_poller(&ctrl);
        }
    });
}

fn current_pair(ctrl: &AppController, pairing: &RelayPairing) -> bool {
    !ctrl.settings.total_privacy_mode() && ctrl.settings.relay_pairing().as_ref() == Some(pairing)
}

enum Inbox {
    Ok,
    Failed,
    Limited,
    Revoked,
}

async fn poll_inbox(
    ctrl: &Arc<AppController>,
    client: &reqwest::Client,
    pairing: &RelayPairing,
    private: &[u8; 32],
    jobs: &mut job_sync::JobSync,
    schedule: &mut polling::Schedule,
) -> Inbox {
    let Ok(response) = client
        .get(format!(
            "{RELAY_BASE_URL}/relay/inbox?device_id={}&to=desktop",
            pairing.device_id
        ))
        .bearer_auth(&pairing.secret)
        .send()
        .await
    else {
        return Inbox::Failed;
    };
    match response.status().as_u16() {
        401 => return Inbox::Revoked,
        429 => return Inbox::Limited,
        200..=299 => {}
        _ => return Inbox::Failed,
    }
    let Ok(data) = response.json::<Value>().await else {
        return Inbox::Failed;
    };
    let Some(messages) = data.get("messages").and_then(Value::as_array) else {
        return Inbox::Failed;
    };
    let mut ack_ids = Vec::new();
    for msg in messages {
        if !current_pair(ctrl, pairing) {
            return Inbox::Failed;
        }
        let Some(id) = msg.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(envelope) = msg.get("envelope_b64").and_then(Value::as_str) else {
            continue;
        };
        // A permanently unreadable envelope must not loop indefinitely or
        // keep an otherwise idle PC in active mode.
        ack_ids.push(id);
        let Ok(opened) = open_from(private, envelope) else {
            continue;
        };
        let Ok(payload) = serde_json::from_slice::<Value>(&opened) else {
            continue;
        };
        let Some(reply) = handle_relay_command(ctrl, &payload, jobs, pairing, id) else {
            continue;
        };
        schedule.command(payload["type"].as_str().unwrap_or_default(), Instant::now());
        if let Ok(bytes) = serde_json::to_vec(&reply)
            && let Ok(sealed) = seal_to(&pairing.phone_pubkey_b64, &bytes)
            && current_pair(ctrl, pairing)
        {
            let _ = relay_send(
                client,
                &pairing.secret,
                &pairing.device_id,
                "phone",
                &sealed,
            )
            .await;
        }
    }
    if !ack_ids.is_empty() && current_pair(ctrl, pairing) {
        let _ = client
            .post(format!("{RELAY_BASE_URL}/relay/ack"))
            .bearer_auth(&pairing.secret)
            .json(&json!({"device_id":pairing.device_id,"ids":ack_ids}))
            .send()
            .await;
    }
    Inbox::Ok
}

async fn notify_phone(client: &reqwest::Client, pairing: &RelayPairing) {
    match client
        .post(format!("{RELAY_BASE_URL}/relay/push/notify"))
        .bearer_auth(&pairing.secret)
        .json(&json!({"device_id":pairing.device_id}))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {}
        Ok(resp) => tracing::warn!("relay: push notify HTTP {}", resp.status()),
        Err(e) => tracing::warn!("relay: push notify failed: {e}"),
    }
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

// ---------------------------------------------------------------------------
// Bot ingress: Slack / GitHub / generic posts queued by the Worker at
// POST /relay/bot/hook/{alias}/{secret}; the desktop drains them here over
// the device-authenticated relay channel and turns each into a PM job.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Deserialize)]
struct BotMessage {
    #[serde(default)]
    id: String,
    #[serde(default = "default_bot_source")]
    source: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    reply_ref: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default)]
    ts: i64,
}

fn default_bot_source() -> String {
    "webhook".to_string()
}

fn parse_bot_messages(v: &Value) -> Vec<BotMessage> {
    v.get("messages")
        .and_then(|m| m.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| serde_json::from_value::<BotMessage>(x.clone()).ok())
                .filter(|m| !m.text.trim().is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn bot_source_label(source: &str) -> &'static str {
    match source {
        "slack" => "Slack",
        "github" => "GitHub",
        _ => "Bot",
    }
}

async fn post_bot_reply(
    client: &reqwest::Client,
    secret: &str,
    device_id: &str,
    reply_ref: &str,
    text: &str,
) {
    match client
        .post(format!("{RELAY_BASE_URL}/relay/bot/reply"))
        .bearer_auth(secret)
        .json(&json!({ "device_id": device_id, "reply_ref": reply_ref, "text": text }))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {}
        Ok(resp) => {
            tracing::warn!(status = %resp.status(), "bot reply POST failed");
        }
        Err(e) => {
            tracing::warn!(error = %e, "bot reply POST failed");
        }
    }
}

async fn drain_bot_queue(
    ctrl: &Arc<AppController>,
    client: &reqwest::Client,
    pairing: &RelayPairing,
) -> bool {
    let alias = match ctrl.settings.relay_bot_alias() {
        Some(a) if !a.is_empty() => a,
        _ => {
            let alias = uuid::Uuid::new_v4().to_string();
            ctrl.settings.set_relay_bot_alias(&alias);
            tracing::info!(
                alias = %alias,
                "relay bot hook: POST https://api.gestu.ca/relay/bot/hook/{alias}/<BOT_SHARED_SECRET> (Slack/GitHub/generic)"
            );
            alias
        }
    };
    let resp = client
        .get(format!(
            "{RELAY_BASE_URL}/relay/bot/drain?device_id={}&alias={}",
            pairing.device_id, alias
        ))
        .bearer_auth(&pairing.secret)
        .send()
        .await;
    let Ok(resp) = resp else { return false };
    if !resp.status().is_success() {
        return false;
    }
    let Ok(v) = resp.json::<Value>().await else {
        return false;
    };
    let messages = parse_bot_messages(&v);
    if !current_pair(ctrl, pairing) {
        return false;
    }
    for msg in &messages {
        dispatch_bot_message(ctrl, client, pairing, msg);
    }
    !messages.is_empty()
}

fn dispatch_bot_message(
    ctrl: &Arc<AppController>,
    client: &reqwest::Client,
    pairing: &RelayPairing,
    msg: &BotMessage,
) {
    let label = bot_source_label(&msg.source);
    let store = &ctrl.conversations_db;
    let project = msg
        .project_id
        .as_deref()
        .and_then(|pid| {
            store
                .get_project(pid)
                .ok()
                .flatten()
                .filter(|p| !p.archived)
        })
        .or_else(|| {
            store.list_projects(false).ok().and_then(|mut ps| {
                if ps.is_empty() {
                    None
                } else {
                    Some(ps.remove(0))
                }
            })
        });
    let Some(project) = project else {
        record_phone_pm_event(
            ctrl,
            format!(
                "[{label}] No project is configured yet — message not started: {}",
                msg.text.trim()
            ),
        );
        return;
    };
    let title = pm_task_title("", msg.text.trim());
    let preset = msg
        .preset
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(SafetyPreset::from_name);
    match start_pm_task(ctrl, &project.id, &title, msg.text.trim(), preset, None) {
        Ok((task_id, _)) => {
            record_phone_pm_event(
                ctrl,
                format!("[{label}] Started job '{title}' in {}.", project.name),
            );
            if let Some(reply_ref) = msg.reply_ref.as_deref().filter(|r| !r.is_empty()) {
                let client2 = client.clone();
                let secret = pairing.secret.clone();
                let device_id = pairing.device_id.clone();
                let reply_ref = reply_ref.to_string();
                let ctrl2 = ctrl.clone();
                let title2 = title.clone();
                ctrl.runtime.spawn(async move {
                    use gestu_storage::WorkTaskStatus;
                    for _ in 0..24 {
                        tokio::time::sleep(Duration::from_secs(15)).await;
                        let task = ctrl2
                            .conversations_db
                            .get_work_task(&task_id)
                            .ok()
                            .flatten();
                        let Some(task) = task else { continue };
                        let done_text = match task.status {
                            WorkTaskStatus::AwaitingReview | WorkTaskStatus::Done => {
                                let preview =
                                    pm_task_result_preview(&ctrl2, &task).unwrap_or_default();
                                format!("Job finished: '{title2}' — {preview}")
                            }
                            WorkTaskStatus::Failed => format!(
                                "Job failed: '{title2}'. Open Gestu on the computer for details."
                            ),
                            WorkTaskStatus::Cancelled => {
                                format!("Job cancelled: '{title2}'.")
                            }
                            _ => continue,
                        };
                        post_bot_reply(&client2, &secret, &device_id, &reply_ref, &done_text).await;
                        return;
                    }
                    post_bot_reply(
                        &client2,
                        &secret,
                        &device_id,
                        &reply_ref,
                        &format!(
                            "Job '{title2}' is still running on Gestu — check the app for progress."
                        ),
                    )
                    .await;
                });
            }
        }
        Err(e) => {
            record_phone_pm_event(ctrl, format!("[{label}] Couldn't start that job: {e}"));
            if let Some(reply_ref) = msg.reply_ref.as_deref().filter(|r| !r.is_empty()) {
                let reply_ref = reply_ref.to_string();
                let secret = pairing.secret.clone();
                let device_id = pairing.device_id.clone();
                let client2 = client.clone();
                ctrl.runtime.spawn(async move {
                    post_bot_reply(
                        &client2,
                        &secret,
                        &device_id,
                        &reply_ref,
                        &format!("Couldn't start that job: {e}"),
                    )
                    .await;
                });
            }
        }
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

    fn pm_project(id: &str) -> Project {
        Project {
            id: id.to_string(),
            name: id.to_string(),
            root_path: String::new(),
            remote_url: None,
            default_branch: None,
            created_at: 0,
            updated_at: 0,
            archived: false,
        }
    }

    #[test]
    fn pm_task_title_prefers_explicit_then_first_line() {
        assert_eq!(pm_task_title("  My job  ", "prompt text"), "My job");
        assert_eq!(
            pm_task_title("", "Fix the login bug\nsecond line"),
            "Fix the login bug"
        );
        assert_eq!(pm_task_title("   ", "   "), "Dispatch");
        let long = "x".repeat(90);
        assert_eq!(pm_task_title("", &long).chars().count(), 60);
        assert_eq!(pm_task_title(&long, "prompt").chars().count(), 80);
    }

    #[test]
    fn malformed_project_is_not_permission_to_dispatch_to_the_first_project() {
        let projects = vec![pm_project("p1"), pm_project("p2")];
        for bad in [json!(" "), json!(null), json!(42), json!({})] {
            let cmd = json!({"project_id": bad});
            assert_eq!(
                pick_pm_project_id(&projects, requested_project(&cmd)),
                None,
                "{bad}"
            );
        }
        assert_eq!(requested_project(&json!({})), None);
        assert_eq!(requested_project(&json!({"project_id":" p2 "})), Some("p2"));
    }

    #[test]
    fn project_defaults_only_when_unspecified() {
        let projects = vec![pm_project("p1"), pm_project("p2")];
        assert_eq!(
            pick_pm_project_id(&projects, Some("p2")).as_deref(),
            Some("p2")
        );
        assert_eq!(pick_pm_project_id(&projects, Some("gone")), None);
        assert_eq!(pick_pm_project_id(&projects, None).as_deref(), Some("p1"));
        assert_eq!(pick_pm_project_id(&[], Some("p1")), None);
        assert_eq!(pick_pm_project_id(&[], None), None);
    }

    #[test]
    fn parse_bot_messages_filters_blanks_and_defaults_source() {
        let v = json!({
            "ok": true,
            "messages": [
                {"id": "1", "source": "slack", "text": "fix it", "reply_ref": "https://hooks.slack.com/x", "project_id": null, "preset": "standard", "ts": 5},
                {"id": "2", "text": "  "},
                {"id": "3", "text": "github thing"}
            ]
        });
        let msgs = parse_bot_messages(&v);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].source, "slack");
        assert_eq!(
            msgs[0].reply_ref.as_deref(),
            Some("https://hooks.slack.com/x")
        );
        assert_eq!(msgs[0].preset.as_deref(), Some("standard"));
        assert_eq!(msgs[1].source, "webhook");
        assert!(parse_bot_messages(&json!({"ok": true})).is_empty());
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
