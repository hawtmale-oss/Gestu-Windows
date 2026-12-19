//! Passphrase-encrypted `.gss1` backup & import helpers using PBKDF2-HMAC-SHA256 + AES-256-GCM.
//!
//! Binary `.gss1` layout (sharing [`gestu_crypto::gss1::MAGIC`]):
//! - `MAGIC` (`b"GSS1"`, 4 bytes)
//! - `version` (`1u8`, 1 byte)
//! - `iterations` (`u32` big-endian, 4 bytes; default `100_000`)
//! - `salt` (16 bytes)
//! - `iv` (12 bytes, matching [`gestu_crypto::gss1::GCM_IV_BYTES`])
//! - `ciphertext || gcm_tag` (`N + 16` bytes, tag = [`gestu_crypto::gss1::GCM_TAG_BYTES`])
//!
//! On import, [`decrypt_backup_bytes`] transparently handles both binary `.gss1` backups and
//! Android's `SettingsEncryption.kt` JSON envelope (`{"encrypted":true,"kdf":"PBKDF2-HMAC-SHA256",...}`).

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::Engine as _;
use gestu_crypto::gss1::{GCM_IV_BYTES, GCM_TAG_BYTES, KEY_BYTES, MAGIC};
use serde::Deserialize;

pub const BACKUP_FORMAT_VERSION: u8 = 1;
pub const DEFAULT_PBKDF2_ITERATIONS: u32 = 100_000;
pub const SALT_BYTES: usize = 16;
const HEADER_LEN: usize = 4 + 1 + 4 + SALT_BYTES + GCM_IV_BYTES; // 37 bytes

/// Returns `true` if `bytes` begins with the `GSS1` encrypted backup magic header.
pub fn is_gss1_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= HEADER_LEN + GCM_TAG_BYTES && bytes[..4] == MAGIC
}

/// Returns `true` if `bytes` looks like an Android `SettingsEncryption.kt` JSON encrypted envelope.
pub fn is_android_encrypted_json(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let trimmed = text.trim_start();
    if !trimmed.starts_with('{') {
        return false;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return false;
    };
    val.get("encrypted").and_then(|v| v.as_bool()) == Some(true)
        && val.get("ciphertext").and_then(|v| v.as_str()).is_some()
        && val.get("salt").and_then(|v| v.as_str()).is_some()
        && val.get("iv").and_then(|v| v.as_str()).is_some()
}

/// Keep ciphertext last for Android's streaming SettingsEncryption reader.
pub fn encrypt_portable_backup(plaintext: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    if passphrase.is_empty() {
        return Err("Enter a passphrase to encrypt the backup.".into());
    }
    #[derive(serde::Serialize)]
    struct Envelope {
        version: u8,
        encrypted: bool,
        algorithm: &'static str,
        kdf: &'static str,
        iterations: u32,
        salt: String,
        iv: String,
        ciphertext: String,
    }
    let salt = rand::random::<[u8; SALT_BYTES]>();
    let iv = rand::random::<[u8; GCM_IV_BYTES]>();
    let iterations = DEFAULT_PBKDF2_ITERATIONS;
    let key = pbkdf2_hmac_sha256(passphrase.as_bytes(), &salt, iterations);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| "Invalid backup key.")?;
    let bytes = cipher
        .encrypt(&Nonce::from(iv), plaintext)
        .map_err(|_| "Backup encryption failed.")?;
    let b64 = base64::engine::general_purpose::STANDARD;
    serde_json::to_vec(&Envelope {
        version: BACKUP_FORMAT_VERSION,
        encrypted: true,
        algorithm: "AES-256-GCM",
        kdf: "PBKDF2-HMAC-SHA256",
        iterations,
        salt: b64.encode(salt),
        iv: b64.encode(iv),
        ciphertext: b64.encode(bytes),
    })
    .map_err(|e| e.to_string())
}

/// Encrypts `plaintext` with `passphrase` into a binary `.gss1` backup blob.
pub fn encrypt_backup_gss1(plaintext: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    encrypt_backup_gss1_with_iterations(plaintext, passphrase, DEFAULT_PBKDF2_ITERATIONS)
}

/// Encrypts `plaintext` with a caller-specified PBKDF2 iteration count (useful for fast unit tests).
pub fn encrypt_backup_gss1_with_iterations(
    plaintext: &[u8],
    passphrase: &str,
    iterations: u32,
) -> Result<Vec<u8>, String> {
    if passphrase.is_empty() {
        return Err("Enter a passphrase to encrypt the backup.".into());
    }
    if iterations == 0 {
        return Err("PBKDF2 iteration count must be positive.".into());
    }

    let rand_block = os_random_32();
    let mut salt = [0u8; SALT_BYTES];
    salt.copy_from_slice(&rand_block[..SALT_BYTES]);
    let mut iv = [0u8; GCM_IV_BYTES];
    iv.copy_from_slice(&rand_block[SALT_BYTES..SALT_BYTES + GCM_IV_BYTES]);

    let key = pbkdf2_hmac_sha256(passphrase.as_bytes(), &salt, iterations);
    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(&MAGIC);
    header.push(BACKUP_FORMAT_VERSION);
    header.extend_from_slice(&iterations.to_be_bytes());
    header.extend_from_slice(&salt);
    header.extend_from_slice(&iv);

    // Authenticate header prefix as AAD so tampering with version/iterations/salt/iv fails GCM auth.
    let (ciphertext, tag) = aes_256_gcm_encrypt(&key, &iv, &header, plaintext);

    let mut out = Vec::with_capacity(HEADER_LEN + ciphertext.len() + GCM_TAG_BYTES);
    out.extend_from_slice(&header);
    out.extend_from_slice(&ciphertext);
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Decrypts either a binary `.gss1` backup or an Android `SettingsEncryption.kt` JSON envelope.
pub fn decrypt_backup_bytes(bytes: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    if passphrase.is_empty() {
        return Err("Enter the backup passphrase to decrypt.".into());
    }
    if is_gss1_bytes(bytes) {
        return decrypt_gss1_binary(bytes, passphrase);
    }
    if is_android_encrypted_json(bytes) {
        return decrypt_android_json_envelope(bytes, passphrase);
    }
    Err("File is not a valid .gss1 or encrypted Gestu backup.".into())
}

fn decrypt_gss1_binary(bytes: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    if bytes.len() < HEADER_LEN + GCM_TAG_BYTES || bytes[..4] != MAGIC {
        return Err("Invalid .gss1 header or truncated file.".into());
    }
    let version = bytes[4];
    if version != BACKUP_FORMAT_VERSION {
        return Err(format!("Unsupported .gss1 backup version: {version}"));
    }
    let iterations = u32::from_be_bytes([bytes[5], bytes[6], bytes[7], bytes[8]]);
    if iterations == 0 || iterations > 5_000_000 {
        return Err(format!("Invalid PBKDF2 iteration count: {iterations}"));
    }
    let salt = &bytes[9..9 + SALT_BYTES];
    let iv_slice = &bytes[9 + SALT_BYTES..HEADER_LEN];
    let mut iv = [0u8; GCM_IV_BYTES];
    iv.copy_from_slice(iv_slice);

    let aad = &bytes[..HEADER_LEN];
    let ct_and_tag = &bytes[HEADER_LEN..];
    let ct_len = ct_and_tag.len() - GCM_TAG_BYTES;
    let ciphertext = &ct_and_tag[..ct_len];
    let mut tag = [0u8; GCM_TAG_BYTES];
    tag.copy_from_slice(&ct_and_tag[ct_len..]);

    let key = pbkdf2_hmac_sha256(passphrase.as_bytes(), salt, iterations);
    aes_256_gcm_decrypt(&key, &iv, aad, ciphertext, &tag)
        .ok_or_else(|| "Decryption failed: wrong passphrase or corrupted .gss1 backup.".into())
}

#[derive(Debug, Deserialize)]
struct AndroidEncryptedEnvelope {
    version: Option<u8>,
    algorithm: Option<String>,
    kdf: Option<String>,
    encrypted: bool,
    #[serde(default = "default_iterations")]
    iterations: u32,
    salt: String,
    iv: String,
    ciphertext: String,
}

fn default_iterations() -> u32 {
    DEFAULT_PBKDF2_ITERATIONS
}

fn decrypt_android_json_envelope(bytes: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    let env: AndroidEncryptedEnvelope = serde_json::from_slice(bytes)
        .map_err(|e| format!("Invalid encrypted JSON envelope: {e}"))?;
    if env.version.is_some_and(|v| v != BACKUP_FORMAT_VERSION)
        || env.algorithm.is_some_and(|v| v != "AES-256-GCM")
        || env.kdf.is_some_and(|v| v != "PBKDF2-HMAC-SHA256")
    {
        return Err("Unsupported backup format.".into());
    }
    if !env.encrypted {
        return Err("Envelope is not marked encrypted.".into());
    }
    if env.iterations == 0 || env.iterations > 5_000_000 {
        return Err(format!(
            "Invalid PBKDF2 iteration count: {}",
            env.iterations
        ));
    }
    let b64 = base64::engine::general_purpose::STANDARD;
    let salt = b64
        .decode(env.salt.trim())
        .map_err(|e| format!("Invalid base64 salt: {e}"))?;
    let iv_vec = b64
        .decode(env.iv.trim())
        .map_err(|e| format!("Invalid base64 IV: {e}"))?;
    if iv_vec.len() != GCM_IV_BYTES {
        return Err("Encrypted backup IV must be 12 bytes.".into());
    }
    let mut iv = [0u8; GCM_IV_BYTES];
    iv.copy_from_slice(&iv_vec);

    let ct_and_tag = b64
        .decode(env.ciphertext.trim())
        .map_err(|e| format!("Invalid base64 ciphertext: {e}"))?;
    if ct_and_tag.len() < GCM_TAG_BYTES {
        return Err("Encrypted ciphertext truncated.".into());
    }
    let key = pbkdf2_hmac_sha256(passphrase.as_bytes(), &salt, env.iterations);
    Aes256Gcm::new_from_slice(&key)
        .map_err(|_| "Invalid backup key.")?
        .decrypt(&Nonce::from(iv), ct_and_tag.as_slice())
        .map_err(|_| "Decryption failed: wrong passphrase or corrupted backup.".into())
}

/// Generates 32 OS-CSPRNG bytes using `uuid::Uuid::new_v4` (backed by `getrandom`) mixed through SHA-256.
fn os_random_32() -> [u8; 32] {
    let mut seed = [0u8; 48];
    seed[0..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    seed[16..32].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    seed[32..48].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    sha256(&seed)
}

// ============================================================================
// Pure-Rust FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256, RFC 2898 PBKDF2-SHA256
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha256(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(64 + data.len());
    for b in k_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(data);
    let inner_hash = sha256(&inner);

    let mut outer = [0u8; 96];
    for (i, b) in k_block.iter().enumerate() {
        outer[i] = b ^ 0x5c;
    }
    outer[64..96].copy_from_slice(&inner_hash);
    sha256(&outer)
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; KEY_BYTES] {
    // 32-byte output = exactly 1 block (block index = 1u32 big-endian).
    let mut salt_block = Vec::with_capacity(salt.len() + 4);
    salt_block.extend_from_slice(salt);
    salt_block.extend_from_slice(&1u32.to_be_bytes());

    let mut u = hmac_sha256(password, &salt_block);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for (dst, src) in out.iter_mut().zip(u.iter()) {
            *dst ^= *src;
        }
    }
    out
}

// ============================================================================
// Pure-Rust FIPS 197 AES-256 + NIST SP 800-38D AES-256-GCM
// ============================================================================

const AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const RCON: [u8; 8] = [0x00, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40];

fn aes256_expand_key(key: &[u8; 32]) -> [[u8; 16]; 15] {
    let mut w = [[0u8; 4]; 60];
    for i in 0..8 {
        w[i] = [key[4 * i], key[4 * i + 1], key[4 * i + 2], key[4 * i + 3]];
    }
    for i in 8..60 {
        let mut temp = w[i - 1];
        if i % 8 == 0 {
            temp = [
                AES_SBOX[temp[1] as usize] ^ RCON[i / 8],
                AES_SBOX[temp[2] as usize],
                AES_SBOX[temp[3] as usize],
                AES_SBOX[temp[0] as usize],
            ];
        } else if i % 8 == 4 {
            temp = [
                AES_SBOX[temp[0] as usize],
                AES_SBOX[temp[1] as usize],
                AES_SBOX[temp[2] as usize],
                AES_SBOX[temp[3] as usize],
            ];
        }
        for b in 0..4 {
            w[i][b] = w[i - 8][b] ^ temp[b];
        }
    }
    let mut rk = [[0u8; 16]; 15];
    for r in 0..15 {
        for c in 0..4 {
            rk[r][4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
        }
    }
    rk
}

#[inline]
fn xtime(x: u8) -> u8 {
    (x << 1) ^ (if (x & 0x80) != 0 { 0x1b } else { 0 })
}

fn aes256_encrypt_block(rk: &[[u8; 16]; 15], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }
    for round in 1..14 {
        for byte in &mut s {
            *byte = AES_SBOX[*byte as usize];
        }
        // ShiftRows (column-major)
        let t = s;
        s[1] = t[5];
        s[5] = t[9];
        s[9] = t[13];
        s[13] = t[1];

        s[2] = t[10];
        s[6] = t[14];
        s[10] = t[2];
        s[14] = t[6];

        s[3] = t[15];
        s[7] = t[3];
        s[11] = t[7];
        s[15] = t[11];

        // MixColumns
        for col in 0..4 {
            let i = col * 4;
            let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
            let tmp = a0 ^ a1 ^ a2 ^ a3;
            s[i] = a0 ^ tmp ^ xtime(a0 ^ a1);
            s[i + 1] = a1 ^ tmp ^ xtime(a1 ^ a2);
            s[i + 2] = a2 ^ tmp ^ xtime(a2 ^ a3);
            s[i + 3] = a3 ^ tmp ^ xtime(a3 ^ a0);
        }
        for i in 0..16 {
            s[i] ^= rk[round][i];
        }
    }
    // Final round (no MixColumns)
    for byte in &mut s {
        *byte = AES_SBOX[*byte as usize];
    }
    let t = s;
    s[1] = t[5];
    s[5] = t[9];
    s[9] = t[13];
    s[13] = t[1];
    s[2] = t[10];
    s[6] = t[14];
    s[10] = t[2];
    s[14] = t[6];
    s[3] = t[15];
    s[7] = t[3];
    s[11] = t[7];
    s[15] = t[11];
    for i in 0..16 {
        s[i] ^= rk[14][i];
    }
    s
}

/// Multiplication in GF(2^128) with polynomial x^128 + x^7 + x^2 + x + 1 (NIST SP 800-38D).
fn gf128_mul(x: u128, y: u128) -> u128 {
    let mut z: u128 = 0;
    let mut v = y;
    for i in 0..128 {
        if ((x >> (127 - i)) & 1) != 0 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb != 0 {
            v ^= 0xE100_0000_0000_0000_0000_0000_0000_0000_u128;
        }
    }
    z
}

fn ghash(h_subkey: [u8; 16], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let h = u128::from_be_bytes(h_subkey);
    let mut y: u128 = 0;

    let mut feed = |data: &[u8]| {
        for chunk in data.chunks(16) {
            let mut blk = [0u8; 16];
            blk[..chunk.len()].copy_from_slice(chunk);
            y ^= u128::from_be_bytes(blk);
            y = gf128_mul(y, h);
        }
    };
    feed(aad);
    feed(ciphertext);

    let mut len_blk = [0u8; 16];
    len_blk[0..8].copy_from_slice(&((aad.len() as u64).wrapping_mul(8)).to_be_bytes());
    len_blk[8..16].copy_from_slice(&((ciphertext.len() as u64).wrapping_mul(8)).to_be_bytes());
    y ^= u128::from_be_bytes(len_blk);
    y = gf128_mul(y, h);
    y.to_be_bytes()
}

fn inc32(counter: &mut [u8; 16]) {
    let n =
        u32::from_be_bytes([counter[12], counter[13], counter[14], counter[15]]).wrapping_add(1);
    counter[12..16].copy_from_slice(&n.to_be_bytes());
}

fn aes_256_gcm_encrypt(
    key: &[u8; 32],
    iv: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> (Vec<u8>, [u8; 16]) {
    let rk = aes256_expand_key(key);
    let h = aes256_encrypt_block(&rk, &[0u8; 16]);

    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(iv);
    j0[15] = 1;

    let mut ctr = j0;
    let mut ciphertext = Vec::with_capacity(plaintext.len());
    for chunk in plaintext.chunks(16) {
        inc32(&mut ctr);
        let keystream = aes256_encrypt_block(&rk, &ctr);
        for (i, &p) in chunk.iter().enumerate() {
            ciphertext.push(p ^ keystream[i]);
        }
    }

    let s = ghash(h, aad, &ciphertext);
    let ej0 = aes256_encrypt_block(&rk, &j0);
    let mut tag = [0u8; 16];
    for i in 0..16 {
        tag[i] = s[i] ^ ej0[i];
    }
    (ciphertext, tag)
}

fn aes_256_gcm_decrypt(
    key: &[u8; 32],
    iv: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
    expected_tag: &[u8; 16],
) -> Option<Vec<u8>> {
    let rk = aes256_expand_key(key);
    let h = aes256_encrypt_block(&rk, &[0u8; 16]);

    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(iv);
    j0[15] = 1;

    let s = ghash(h, aad, ciphertext);
    let ej0 = aes256_encrypt_block(&rk, &j0);
    let mut diff: u8 = 0;
    for i in 0..16 {
        diff |= (s[i] ^ ej0[i]) ^ expected_tag[i];
    }
    if diff != 0 {
        return None;
    }

    let mut ctr = j0;
    let mut plaintext = Vec::with_capacity(ciphertext.len());
    for chunk in ciphertext.chunks(16) {
        inc32(&mut ctr);
        let keystream = aes256_encrypt_block(&rk, &ctr);
        for (i, &c) in chunk.iter().enumerate() {
            plaintext.push(c ^ keystream[i]);
        }
    }
    Some(plaintext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_json_roundtrip() {
        let data = br#"{"version":1,"conversations":[]}"#;
        let bytes = encrypt_portable_backup(data, "test password").unwrap();
        assert!(is_android_encrypted_json(&bytes));
        assert_eq!(decrypt_backup_bytes(&bytes, "test password").unwrap(), data);
    }

    fn hex_encode(bytes: &[u8]) -> String {
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    fn hex_decode(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn sha256_and_hmac_match_standard_vectors() {
        assert_eq!(
            hex_encode(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // RFC 4231 Test Case 2
        assert_eq!(
            hex_encode(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // PBKDF2-HMAC-SHA256 vector (password="password", salt="salt", c=1, dkLen=32)
        assert_eq!(
            hex_encode(&pbkdf2_hmac_sha256(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
    }

    #[test]
    fn aes_256_gcm_matches_nist_test_case_14() {
        // NIST SP 800-38D Test Case 14 (AES-256-GCM, 96-bit IV, 128-bit plaintext, empty AAD)
        let key: [u8; 32] = [0u8; 32];
        let iv: [u8; 12] = [0u8; 12];
        let pt = [0u8; 16];
        let (ct, tag) = aes_256_gcm_encrypt(&key, &iv, &[], &pt);
        assert_eq!(hex_encode(&ct), "cea7403d4d606b6e074ec5d3baf39d18");
        assert_eq!(hex_encode(&tag), "d0d1c8a799996bf0265b98b5d48ab919");

        let decrypted = aes_256_gcm_decrypt(&key, &iv, &[], &ct, &tag).expect("decrypt");
        assert_eq!(decrypted, pt);
    }

    #[test]
    fn gss1_encrypted_backup_round_trips_and_rejects_bad_passphrase() {
        let payload = br#"{"soul":"Be concise and helpful.","api_key":"sk-test-secret-12345"}"#;
        let encrypted =
            encrypt_backup_gss1_with_iterations(payload, "correct horse battery staple", 2_000)
                .expect("encrypt");
        assert!(is_gss1_bytes(&encrypted));
        assert_eq!(&encrypted[..4], &MAGIC);
        // Plaintext secret must not appear anywhere in the encrypted output.
        assert!(!encrypted.windows(14).any(|w| w == b"sk-test-secret"));

        let decrypted =
            decrypt_backup_bytes(&encrypted, "correct horse battery staple").expect("decrypt");
        assert_eq!(decrypted.as_slice(), payload);

        // Wrong passphrase must fail authentication.
        assert!(decrypt_backup_bytes(&encrypted, "wrong passphrase").is_err());

        // Flipping a byte in ciphertext or header must fail authentication.
        let mut tampered = encrypted.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert!(decrypt_backup_bytes(&tampered, "correct horse battery staple").is_err());
    }

    #[test]
    fn android_json_encrypted_envelope_decrypts_cleanly() {
        let salt = hex_decode("00112233445566778899aabbccddeeff");
        let iv_bytes = hex_decode("0102030405060708090a0b0c");
        let mut iv = [0u8; 12];
        iv.copy_from_slice(&iv_bytes);
        let key = pbkdf2_hmac_sha256(b"my-pass", &salt, 1_000);
        let pt = br#"{"current_service_id":"openai"}"#;
        let (ct, tag) = aes_256_gcm_encrypt(&key, &iv, &[], pt);
        let mut ct_tag = ct;
        ct_tag.extend_from_slice(&tag);
        let b64 = base64::engine::general_purpose::STANDARD;
        let envelope = serde_json::json!({
            "version": 1,
            "encrypted": true,
            "algorithm": "AES-256-GCM",
            "kdf": "PBKDF2-HMAC-SHA256",
            "iterations": 1000,
            "salt": b64.encode(&salt),
            "iv": b64.encode(&iv),
            "ciphertext": b64.encode(&ct_tag),
        })
        .to_string();

        assert!(is_android_encrypted_json(envelope.as_bytes()));
        let dec = decrypt_backup_bytes(envelope.as_bytes(), "my-pass").expect("android decrypt");
        assert_eq!(dec.as_slice(), pt);
    }
}
