//! E2E probe: acts as the phone against the production relay +
//! a running Gestu Desktop. Usage: relay_probe <6-digit-code>
//! Flow: pubkey lookup -> complete pairing (sealed secret) ->
//! sealed needs_you command -> poll inbox for sealed reply -> ack
//! -> revoke. Prints PASS/FAIL markers for scripted verification.

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use hkdf::Hkdf;
use rand::Rng;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

const BASE: &str = "https://api.gestu.ca";

fn sha256hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn session_key(shared: &[u8; 32]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(None, shared);
    let mut key = [0u8; 32];
    let _ = hk.expand(b"gestu-relay-v1", &mut key);
    key
}

fn seal_to(pubkey_b64: &str, plaintext: &[u8]) -> Result<String, String> {
    let pk_raw = B64.decode(pubkey_b64).map_err(|e| e.to_string())?;
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&pk_raw);
    let mut eph_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut eph_bytes);
    let eph_secret = StaticSecret::from(eph_bytes);
    let shared = eph_secret.diffie_hellman(&PublicKey::from(pk)).to_bytes();
    if shared == [0u8; 32] {
        return Err("low-order recipient".into());
    }
    let key = session_key(&shared);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "cipher".to_string())?;
    let mut nonce = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce);
    let nonce_ref = Nonce::try_from(nonce.as_slice()).map_err(|_| "nonce".to_string())?;
    let ct = cipher
        .encrypt(&nonce_ref, plaintext)
        .map_err(|_| "encrypt".to_string())?;
    let mut envelope = Vec::new();
    envelope.extend_from_slice(&PublicKey::from(&eph_secret).to_bytes());
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&ct);
    Ok(B64.encode(envelope))
}

fn open_from(priv_bytes: &[u8; 32], envelope_b64: &str) -> Result<Vec<u8>, String> {
    let raw = B64.decode(envelope_b64).map_err(|e| e.to_string())?;
    if raw.len() < 32 + 12 + 16 {
        return Err("short".into());
    }
    let (eph_pub, rest) = raw.split_at(32);
    let (nonce, ct) = rest.split_at(12);
    let mut eph = [0u8; 32];
    eph.copy_from_slice(eph_pub);
    let shared = StaticSecret::from(*priv_bytes)
        .diffie_hellman(&PublicKey::from(eph))
        .to_bytes();
    if shared == [0u8; 32] {
        return Err("low-order ephemeral".into());
    }
    let key = session_key(&shared);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "cipher".to_string())?;
    let nonce_ref = Nonce::try_from(nonce).map_err(|_| "nonce".to_string())?;
    cipher
        .decrypt(&nonce_ref, ct)
        .map_err(|_| "decrypt".to_string())
}

#[tokio::main]
async fn main() {
    let code = std::env::args().nth(1).expect("usage: relay_probe <code>");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .user_agent("Gestu/2.8.2 (Windows; relay)")
        .build()
        .unwrap();

    // 1. Desktop pubkey lookup by code hash.
    let code_hash = sha256hex(&code);
    let resp = client
        .get(format!("{BASE}/relay/pair/pubkey?code_hash={code_hash}"))
        .send()
        .await
        .expect("pubkey request");
    assert!(
        resp.status().is_success(),
        "pubkey lookup HTTP {}",
        resp.status()
    );
    let v: Value = resp.json().await.expect("pubkey json");
    let desktop_pub = v["desktop_pubkey"]
        .as_str()
        .expect("desktop_pubkey")
        .to_string();
    println!("PUBKEY-OK");

    // 2. Phone identity + secret, complete pairing.
    let mut priv_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut priv_bytes);
    let phone_pub = B64.encode(PublicKey::from(&StaticSecret::from(priv_bytes)).to_bytes());
    let device_id = uuid::Uuid::new_v4().to_string();
    let mut secret_bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut secret_bytes);
    let secret = hex::encode(secret_bytes);
    let envelope = seal_to(
        &desktop_pub,
        serde_json::to_vec(&json!({ "secret": secret, "device_id": device_id }))
            .unwrap()
            .as_slice(),
    )
    .expect("seal complete");
    let resp = client
        .post(format!("{BASE}/relay/pair/complete"))
        .json(&json!({
            "code": code,
            "phone_name": "RelayProbe",
            "phone_pubkey": phone_pub,
            "envelope_b64": envelope,
            "secret_hash": sha256hex(&secret),
            "device_id": device_id,
        }))
        .send()
        .await
        .expect("complete request");
    assert!(
        resp.status().is_success(),
        "complete HTTP {}",
        resp.status()
    );
    println!("COMPLETE-OK device={device_id}");

    // 3. Sealed needs_you command to the desktop inbox.
    let cmd_env = seal_to(
        &desktop_pub,
        serde_json::to_vec(&json!({ "type": "needs_you" }))
            .unwrap()
            .as_slice(),
    )
    .expect("seal cmd");
    let resp = client
        .post(format!("{BASE}/relay/send"))
        .bearer_auth(&secret)
        .json(&json!({ "device_id": device_id, "to": "desktop", "envelope_b64": cmd_env }))
        .send()
        .await
        .expect("send request");
    assert!(resp.status().is_success(), "send HTTP {}", resp.status());
    println!("SEND-OK");

    // 4. Poll phone inbox for the sealed reply (desktop poller runs every 20s).
    let mut found: Option<Value> = None;
    let mut ack_ids: Vec<String> = Vec::new();
    for _ in 0..20 {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        let resp = client
            .get(format!("{BASE}/relay/inbox?device_id={device_id}&to=phone"))
            .bearer_auth(&secret)
            .send()
            .await
            .expect("inbox request");
        if !resp.status().is_success() {
            continue;
        }
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        let Some(messages) = v.get("messages").and_then(|m| m.as_array()) else {
            continue;
        };
        for msg in messages {
            let id = msg
                .get("id")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let env_b64 = msg
                .get("envelope_b64")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if let Ok(opened) = open_from(&priv_bytes, env_b64) {
                if let Ok(payload) = serde_json::from_slice::<Value>(&opened) {
                    if payload.get("type").and_then(|t| t.as_str()) == Some("needs_you_result") {
                        found = Some(payload);
                        ack_ids.push(id);
                    }
                }
            }
        }
        if found.is_some() {
            break;
        }
    }
    let Some(payload) = found else {
        println!("RESULT FAIL (no needs_you_result within timeout)");
        std::process::exit(1);
    };
    let ny = &payload["payload"];
    println!(
        "REPLY-OK approvals={} awaiting_review={}",
        ny.get("approvals").and_then(|x| x.as_u64()).unwrap_or(99),
        ny.get("awaiting_review")
            .and_then(|x| x.as_u64())
            .unwrap_or(99)
    );
    if !ack_ids.is_empty() {
        let _ = client
            .post(format!("{BASE}/relay/ack"))
            .bearer_auth(&secret)
            .json(&json!({ "device_id": device_id, "ids": ack_ids }))
            .send()
            .await;
    }

    // 5. Cleanup: revoke the pairing server-side.
    let resp = client
        .post(format!("{BASE}/relay/revoke"))
        .bearer_auth(&secret)
        .json(&json!({ "device_id": device_id }))
        .send()
        .await
        .expect("revoke request");
    assert!(resp.status().is_success(), "revoke HTTP {}", resp.status());
    println!("REVOKED-OK");
    println!("RESULT PASS");
}
