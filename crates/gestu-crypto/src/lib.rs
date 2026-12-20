pub mod dpapi;
pub mod gss1;

use indexmap::IndexMap;
use std::sync::RwLock;
use zeroize::Zeroizing;

pub use dpapi::{CryptoError, DPAPI_ENTROPY, dpapi_protect, dpapi_unprotect};
pub use gss1::DpapiSettings;

/// Recover-on-poison `RwLock` read (mirror of gestu-storage `db::read_recover`):
/// a panicking holder must not permanently wedge later callers.
pub(crate) fn read_recover<T>(r: &std::sync::RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    match r.read() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

pub(crate) fn write_recover<T>(r: &std::sync::RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    match r.write() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// A subset of typed settings, including explicit absence for checked writes.
/// Grouping keys keeps the existing GSS1 records and Kotlin storage contract.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SettingsBatch(IndexMap<String, Option<String>>);

impl SettingsBatch {
    fn read(values: &IndexMap<String, String>, keys: &[String]) -> Self {
        Self(
            keys.iter()
                .map(|k| (k.clone(), values.get(k).cloned()))
                .collect(),
        )
    }

    fn matches(&self, values: &IndexMap<String, String>) -> bool {
        self.0.iter().all(|(k, v)| values.get(k) == v.as_ref())
    }

    fn apply(&self, values: &mut IndexMap<String, String>) {
        for (key, value) in &self.0 {
            if let Some(value) = value {
                values.insert(key.clone(), value.clone());
            } else {
                values.shift_remove(key);
            }
        }
    }

    pub fn string(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.as_deref()?.strip_prefix("s:")
    }

    pub fn boolean(&self, key: &str) -> Option<bool> {
        match self.0.get(key)?.as_deref()? {
            "b:1" => Some(true),
            "b:0" => Some(false),
            _ => None,
        }
    }

    pub fn put_string(&mut self, key: &str, value: &str) {
        self.0.insert(key.to_owned(), Some(format!("s:{value}")));
    }

    pub fn put_bool(&mut self, key: &str, value: bool) {
        self.0
            .insert(key.to_owned(), Some(format!("b:{}", u8::from(value))));
    }

    pub fn remove(&mut self, key: &str) {
        self.0.insert(key.to_owned(), None);
    }
}

/// Abstract key-value typed settings backend (backed by `DpapiSettings` in production,
/// `InMemorySettings` in unit tests).
pub trait SettingsStore: Send + Sync {
    fn snapshot(&self, keys: &[String]) -> SettingsBatch;
    /// Publish the whole batch only if the checked snapshot still matches.
    fn commit(&self, expected: &SettingsBatch, changes: &SettingsBatch) -> bool;
    fn keys(&self) -> Vec<String>;
    fn has_key(&self, key: &str) -> bool;
    fn remove(&self, key: &str);
    fn clear(&self);

    fn get_string(&self, key: &str) -> Option<String>;
    fn put_string(&self, key: &str, value: &str);

    /// Replace a reviewed value only if its previous contents still match.
    /// Backends without a checked commit cannot accept project writes.
    fn compare_and_set_string(&self, _key: &str, _expected: Option<&str>, _value: &str) -> bool {
        false
    }

    fn get_int(&self, key: &str) -> Option<i32>;
    fn put_int(&self, key: &str, value: i32);

    fn get_long(&self, key: &str) -> Option<i64>;
    fn put_long(&self, key: &str, value: i64);

    fn get_bool(&self, key: &str) -> Option<bool>;
    fn put_bool(&self, key: &str, value: bool);

    fn get_float(&self, key: &str) -> Option<f32>;
    fn put_float(&self, key: &str, value: f32);

    fn get_double(&self, key: &str) -> Option<f64>;
    fn put_double(&self, key: &str, value: f64);
}

/// Thread-safe in-memory implementation of `SettingsStore` for tests.
#[derive(Default)]
pub struct InMemorySettings {
    values: RwLock<IndexMap<String, String>>,
}

impl InMemorySettings {
    pub fn new() -> Self {
        Self::default()
    }

    fn typed(&self, key: &str, tag: &str) -> Option<String> {
        let guard = read_recover(&self.values);
        let raw = guard.get(key)?;
        let rest = raw.strip_prefix(tag)?.strip_prefix(':')?;
        Some(rest.to_string())
    }

    fn put_typed(&self, key: &str, tag: &str, value: &str) {
        write_recover(&self.values).insert(key.to_string(), format!("{tag}:{value}"));
    }
}

impl SettingsStore for InMemorySettings {
    fn snapshot(&self, keys: &[String]) -> SettingsBatch {
        SettingsBatch::read(&read_recover(&self.values), keys)
    }

    fn commit(&self, expected: &SettingsBatch, changes: &SettingsBatch) -> bool {
        let mut values = write_recover(&self.values);
        if !expected.matches(&values) {
            return false;
        }
        changes.apply(&mut values);
        true
    }

    fn keys(&self) -> Vec<String> {
        read_recover(&self.values).keys().cloned().collect()
    }

    fn has_key(&self, key: &str) -> bool {
        read_recover(&self.values).contains_key(key)
    }

    fn remove(&self, key: &str) {
        write_recover(&self.values).shift_remove(key);
    }

    fn clear(&self) {
        write_recover(&self.values).clear();
    }

    fn get_string(&self, key: &str) -> Option<String> {
        self.typed(key, "s")
    }

    fn put_string(&self, key: &str, value: &str) {
        self.put_typed(key, "s", value);
    }

    fn compare_and_set_string(&self, key: &str, expected: Option<&str>, value: &str) -> bool {
        let mut values = write_recover(&self.values);
        if values.get(key) != expected.map(|raw| format!("s:{raw}")).as_ref() {
            return false;
        }
        values.insert(key.to_owned(), format!("s:{value}"));
        true
    }

    fn get_int(&self, key: &str) -> Option<i32> {
        self.typed(key, "i")?.parse().ok()
    }

    fn put_int(&self, key: &str, value: i32) {
        self.put_typed(key, "i", &value.to_string());
    }

    fn get_long(&self, key: &str) -> Option<i64> {
        self.typed(key, "l")?.parse().ok()
    }

    fn put_long(&self, key: &str, value: i64) {
        self.put_typed(key, "l", &value.to_string());
    }

    fn get_bool(&self, key: &str) -> Option<bool> {
        match self.typed(key, "b").as_deref() {
            Some("1") => Some(true),
            Some("0") => Some(false),
            _ => None,
        }
    }

    fn put_bool(&self, key: &str, value: bool) {
        self.put_typed(key, "b", if value { "1" } else { "0" });
    }

    fn get_float(&self, key: &str) -> Option<f32> {
        let bits = self.typed(key, "f")?.parse::<i32>().ok()?;
        Some(f32::from_bits(bits as u32))
    }

    fn put_float(&self, key: &str, value: f32) {
        self.put_typed(key, "f", &(value.to_bits() as i32).to_string());
    }

    fn get_double(&self, key: &str) -> Option<f64> {
        let bits = self.typed(key, "d")?.parse::<i64>().ok()?;
        Some(f64::from_bits(bits as u64))
    }

    fn put_double(&self, key: &str, value: f64) {
        self.put_typed(key, "d", &(value.to_bits() as i64).to_string());
    }
}

/// Key in `DpapiSettings` holding the 64-hex-char SQLCipher AES-256 database key.
pub const KEY_ENCRYPTION_KEY: &str = "encryption_key";

/// Retrieves the existing 32-byte (64 hex char) database encryption key from `store`,
/// or generates, persists, and returns a fresh CSPRNG key.
pub fn get_or_create_db_key(store: &dyn SettingsStore) -> Result<Zeroizing<String>, CryptoError> {
    if let Some(existing) = store.get_string(KEY_ENCRYPTION_KEY) {
        let trimmed = existing.trim();
        if trimmed.len() == 64 && hex::decode(trimmed).is_ok() {
            return Ok(Zeroizing::new(trimmed.to_string()));
        }
    }
    let mut raw = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *raw).map_err(|e| CryptoError::Crypto(format!("CSPRNG failure: {e}")))?;
    let hex_key = Zeroizing::new(hex::encode(*raw));
    store.put_string(KEY_ENCRYPTION_KEY, &hex_key);
    Ok(hex_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gss1::{decode_records, encode_records};
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};

    #[test]
    fn dpapi_settings_round_trips_all_six_typed_tags_and_reopens() {
        let dir = std::env::temp_dir().join(format!("gestu-crypto-test-{}", uuid_stub()));
        let _ = std::fs::remove_dir_all(&dir);

        {
            let store = DpapiSettings::open_preserving_secrets(&dir).expect("open fresh");
            store.put_string("str_k", "hello gestu 🔐");
            store.put_int("int_k", -42);
            store.put_long("long_k", 1_700_000_000_123);
            store.put_bool("bool_t", true);
            store.put_bool("bool_f", false);
            store.put_float("float_k", 1.25_f32);
            store.put_double("double_k", std::f64::consts::PI);

            // Type-tag isolation: reading an int key as string returns None (matches Kotlin).
            assert_eq!(store.get_string("int_k"), None);
        }

        let reopened = DpapiSettings::open_preserving_secrets(&dir).expect("reopen");
        assert_eq!(
            reopened.get_string("str_k").as_deref(),
            Some("hello gestu 🔐")
        );
        assert_eq!(reopened.get_int("int_k"), Some(-42));
        assert_eq!(reopened.get_long("long_k"), Some(1_700_000_000_123));
        assert_eq!(reopened.get_bool("bool_t"), Some(true));
        assert_eq!(reopened.get_bool("bool_f"), Some(false));
        assert_eq!(reopened.get_float("float_k"), Some(1.25_f32));
        assert_eq!(reopened.get_double("double_k"), Some(std::f64::consts::PI));

        // Verify raw file on disk is GSS1-prefixed and does not contain plaintext secret.
        let raw_bin = std::fs::read(dir.join("secure.bin")).unwrap();
        assert_eq!(&raw_bin[..4], b"GSS1");
        assert!(!raw_bin.windows(11).any(|w| w == b"hello gestu"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checked_project_writes_roll_back_if_windows_cannot_replace_the_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("gestu-crypto-project-{}", uuid_stub()));
        std::fs::create_dir(&dir).unwrap();
        let store = DpapiSettings::open(&dir).unwrap();
        assert!(store.compare_and_set_string("view", None, "first"));
        assert!(!store.compare_and_set_string("view", None, "stale"));
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join("secure.bin"))
            .unwrap();
        assert!(!store.compare_and_set_string("view", Some("first"), "second"));
        assert_eq!(store.get_string("view").as_deref(), Some("first"));
        drop(held);
        assert_eq!(
            DpapiSettings::open(&dir)
                .unwrap()
                .get_string("view")
                .as_deref(),
            Some("first")
        );
        assert!(store.compare_and_set_string("view", Some("first"), "third"));
        assert_eq!(
            DpapiSettings::open(&dir)
                .unwrap()
                .get_string("view")
                .as_deref(),
            Some("third")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn java_byte_buffer_big_endian_record_vector_interoperates() {
        // Exact byte vector matching Kotlin `ByteBuffer.putInt(count)` + `(putInt(kLen), k, putInt(vLen), v)`
        let mut expected = Vec::new();
        expected.extend_from_slice(&2_u32.to_be_bytes());
        expected.extend_from_slice(&3_u32.to_be_bytes());
        expected.extend_from_slice(b"key");
        expected.extend_from_slice(&5_u32.to_be_bytes());
        expected.extend_from_slice(b"s:val");
        expected.extend_from_slice(&1_u32.to_be_bytes());
        expected.extend_from_slice(b"n");
        expected.extend_from_slice(&4_u32.to_be_bytes());
        expected.extend_from_slice(b"i:99");

        let decoded = decode_records(&expected).expect("decode vector");
        assert_eq!(decoded.get("key").map(String::as_str), Some("s:val"));
        assert_eq!(decoded.get("n").map(String::as_str), Some("i:99"));
        assert_eq!(encode_records(&decoded).unwrap(), expected);

        // Also test opening a Kotlin-formatted secure.key + secure.bin built manually.
        let dir = std::env::temp_dir().join(format!("gestu-crypto-vec-{}", uuid_stub()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data_key = [0x42u8; 32];
        let sealed_key = dpapi_protect(&data_key).unwrap();
        std::fs::write(dir.join("secure.key"), sealed_key).unwrap();

        let iv = [0x11u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&data_key).unwrap();
        let nonce: Nonce<aes_gcm::aes::cipher::consts::U12> = (&iv[..]).try_into().unwrap();
        let ct = cipher.encrypt(&nonce, expected.as_ref()).unwrap();
        let mut bin = Vec::new();
        bin.extend_from_slice(b"GSS1");
        bin.extend_from_slice(&iv);
        bin.extend_from_slice(&ct);
        std::fs::write(dir.join("secure.bin"), bin).unwrap();

        let opened = DpapiSettings::open(&dir).expect("open synthetic Kotlin store");
        assert_eq!(opened.get_string("key").as_deref(), Some("val"));
        assert_eq!(opened.get_int("n"), Some(99));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_store_sets_aside_without_silently_discarding_backup() {
        let dir = std::env::temp_dir().join(format!("gestu-crypto-corrupt-{}", uuid_stub()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("secure.key"), b"not-valid-dpapi-blob").unwrap();
        std::fs::write(dir.join("secure.bin"), b"GSS1badpayload").unwrap();

        let store = DpapiSettings::open_preserving_secrets(&dir)
            .expect("corrupt store should set aside and recreate");
        store.put_string("fresh", "ok");

        let entries: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            entries
                .iter()
                .any(|n| n.starts_with("secure.key.unreadable-"))
        );
        assert!(
            entries
                .iter()
                .any(|n| n.starts_with("secure.bin.unreadable-"))
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn db_key_is_generated_once_and_reused() {
        let mem = InMemorySettings::new();
        let k1 = get_or_create_db_key(&mem).unwrap();
        assert_eq!(k1.len(), 64);
        let k2 = get_or_create_db_key(&mem).unwrap();
        assert_eq!(&*k1, &*k2);
    }

    fn uuid_stub() -> u128 {
        let mut buf = [0u8; 16];
        getrandom::fill(&mut buf).unwrap();
        u128::from_le_bytes(buf)
    }
}
