use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use indexmap::IndexMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};
use windows::core::PCWSTR;
use zeroize::Zeroizing;

use crate::{SettingsBatch, SettingsStore, read_recover, write_recover};
use crate::dpapi::{CryptoError, dpapi_protect, dpapi_unprotect};

pub const MAGIC: [u8; 4] = *b"GSS1";
pub const GCM_IV_BYTES: usize = 12;
pub const GCM_TAG_BYTES: usize = 16;
pub const KEY_BYTES: usize = 32;

/// Windows DPAPI + AES-256-GCM settings store binary-compatible with Kotlin `DpapiSettings`.
pub struct DpapiSettings {
    data_file: PathBuf,
    data_key: Zeroizing<[u8; KEY_BYTES]>,
    values: RwLock<IndexMap<String, String>>,
    /// Serializes disk persistence without blocking concurrent in-memory `values.read()` callers.
    persist_lock: Mutex<()>,
}

impl DpapiSettings {
    /// Opens or initializes the secure store in `directory`.
    pub fn open(directory: &Path) -> Result<Self, CryptoError> {
        fs::create_dir_all(directory)?;
        let key_file = directory.join("secure.key");
        let data_file = directory.join("secure.bin");

        if !key_file.exists() {
            if data_file.exists() {
                return Err(CryptoError::UnreadableStore(
                    "secure.bin exists without its key".into(),
                ));
            }
            let mut raw_key = Zeroizing::new([0u8; KEY_BYTES]);
            getrandom::fill(&mut *raw_key)
                .map_err(|e| CryptoError::Crypto(format!("CSPRNG failure: {e}")))?;
            let sealed_key = dpapi_protect(&*raw_key)?;
            write_atomically(&key_file, &sealed_key)?;
            return Ok(Self {
                data_file,
                data_key: raw_key,
                values: RwLock::new(IndexMap::new()),
                persist_lock: Mutex::new(()),
            });
        }

        let sealed_key = fs::read(&key_file)?;
        let unprotected = dpapi_unprotect(&sealed_key)?;
        if unprotected.len() != KEY_BYTES {
            return Err(CryptoError::UnreadableStore(
                "sealed key has the wrong length".into(),
            ));
        }
        let mut raw_key = Zeroizing::new([0u8; KEY_BYTES]);
        raw_key.copy_from_slice(&unprotected);

        if !data_file.exists() {
            return Ok(Self {
                data_file,
                data_key: raw_key,
                values: RwLock::new(IndexMap::new()),
                persist_lock: Mutex::new(()),
            });
        }

        let bytes = fs::read(&data_file)?;
        if bytes.len() < MAGIC.len() + GCM_IV_BYTES + GCM_TAG_BYTES || bytes[..4] != MAGIC {
            return Err(CryptoError::UnreadableStore(
                "secure.bin is not a Gestu secure store".into(),
            ));
        }

        let iv = &bytes[4..4 + GCM_IV_BYTES];
        let ciphertext = &bytes[4 + GCM_IV_BYTES..];
        let cipher = Aes256Gcm::new_from_slice(&*raw_key)
            .map_err(|e| CryptoError::Crypto(format!("AES key init failed: {e}")))?;
        let nonce: Nonce<aes_gcm::aes::cipher::consts::U12> = iv
            .try_into()
            .map_err(|_| CryptoError::UnreadableStore("invalid GCM IV length".into()))?;
        let plain = Zeroizing::new(
            cipher
                .decrypt(&nonce, ciphertext)
                .map_err(|_| CryptoError::UnreadableStore("secure.bin failed authentication".into()))?,
        );
        let decoded = decode_records(&plain)?;
        Ok(Self {
            data_file,
            data_key: raw_key,
            values: RwLock::new(decoded),
            persist_lock: Mutex::new(()),
        })
    }

    /// Opens the store, setting corrupted/wrong-machine files aside as `*.unreadable-<epoch>`
    /// and retrying transient I/O errors once without deleting anything.
    pub fn open_preserving_secrets(directory: &Path) -> Result<Self, CryptoError> {
        let set_aside = || {
            let stamp = epoch_millis();
            for name in ["secure.key", "secure.bin"] {
                let path = directory.join(name);
                if path.exists() {
                    let backup = directory.join(format!("{name}.unreadable-{stamp}"));
                    let _ = fs::rename(&path, backup);
                }
            }
        };

        match Self::open(directory) {
            Ok(store) => Ok(store),
            Err(CryptoError::UnreadableStore(_)) => {
                set_aside();
                Self::open(directory)
            }
            Err(_first) => {
                std::thread::sleep(Duration::from_millis(200));
                match Self::open(directory) {
                    Ok(store) => Ok(store),
                    Err(CryptoError::UnreadableStore(_)) => {
                        set_aside();
                        Self::open(directory)
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    fn persist_locked(&self, map: &IndexMap<String, String>) -> Result<(), CryptoError> {
        let plain = Zeroizing::new(encode_records(map)?);
        let mut iv = [0u8; GCM_IV_BYTES];
        getrandom::fill(&mut iv)
            .map_err(|e| CryptoError::Crypto(format!("CSPRNG failure: {e}")))?;
        let cipher = Aes256Gcm::new_from_slice(&*self.data_key)
            .map_err(|e| CryptoError::Crypto(format!("AES key init failed: {e}")))?;
        let nonce: Nonce<aes_gcm::aes::cipher::consts::U12> = (&iv[..])
            .try_into()
            .map_err(|_| CryptoError::Crypto("invalid IV".into()))?;
        let sealed = cipher
            .encrypt(&nonce, plain.as_ref())
            .map_err(|e| CryptoError::Crypto(format!("AES-GCM encrypt failed: {e}")))?;

        let mut out = Vec::with_capacity(MAGIC.len() + GCM_IV_BYTES + sealed.len());
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&iv);
        out.extend_from_slice(&sealed);
        write_atomically(&self.data_file, &out)
    }

    fn typed(&self, key: &str, tag: &str) -> Option<String> {
        let guard = read_recover(&self.values);
        let raw = guard.get(key)?;
        let rest = raw.strip_prefix(tag)?.strip_prefix(':')?;
        Some(rest.to_string())
    }

    fn put_typed(&self, key: &str, tag: &str, value: &str) {
        let encoded = format!("{tag}:{value}");
        // Acquire persist_lock first so on-disk ordering matches mutation order, while releasing
        // `self.values.write()` BEFORE AES-GCM encryption and Windows atomic rename so UI readers
        // never stall behind disk I/O.
        let _disk_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = {
            let mut guard = write_recover(&self.values);
            if guard.get(key).is_some_and(|existing| existing == &encoded) {
                return;
            }
            guard.insert(key.to_string(), encoded);
            guard.clone()
        };
        if let Err(err) = self.persist_locked(&snapshot) {
            eprintln!("GestuSecureStore: persist failed for {key}: {err}");
        }
    }
}

impl SettingsStore for DpapiSettings {
    fn snapshot(&self, keys: &[String]) -> SettingsBatch {
        SettingsBatch::read(&read_recover(&self.values), keys)
    }

    fn commit(&self, expected: &SettingsBatch, changes: &SettingsBatch) -> bool {
        let _disk_guard = self.persist_lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut next = {
            let current = read_recover(&self.values);
            if !expected.matches(&current) { return false; }
            current.clone()
        };
        changes.apply(&mut next);
        // Readers retain the previous complete record until atomic replacement succeeds.
        if self.persist_locked(&next).is_err() { return false; }
        *write_recover(&self.values) = next;
        true
    }

    fn keys(&self) -> Vec<String> {
        read_recover(&self.values)
            .keys()
            .cloned()
            .collect()
    }

    fn has_key(&self, key: &str) -> bool {
        read_recover(&self.values)
            .contains_key(key)
    }

    fn remove(&self, key: &str) {
        let _disk_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = {
            let mut guard = write_recover(&self.values);
            if guard.shift_remove(key).is_none() {
                return;
            }
            guard.clone()
        };
        let _ = self.persist_locked(&snapshot);
    }

    fn clear(&self) {
        let _disk_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let snapshot = {
            let mut guard = write_recover(&self.values);
            if guard.is_empty() {
                return;
            }
            guard.clear();
            guard.clone()
        };
        let _ = self.persist_locked(&snapshot);
    }

    fn get_string(&self, key: &str) -> Option<String> {
        self.typed(key, "s")
    }

    fn put_string(&self, key: &str, value: &str) {
        self.put_typed(key, "s", value);
    }

    fn compare_and_set_string(&self, key: &str, expected: Option<&str>, value: &str) -> bool {
        let _disk_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (previous, snapshot) = {
            let mut values = write_recover(&self.values);
            if values.get(key) != expected.map(|raw| format!("s:{raw}")).as_ref() {
                return false;
            }
            if expected == Some(value) {
                return true;
            }
            let prev = values.insert(key.to_owned(), format!("s:{value}"));
            (prev, values.clone())
        };
        if self.persist_locked(&snapshot).is_ok() {
            return true;
        }
        // Roll back the in-process view if the atomic file replacement failed.
        let mut values = write_recover(&self.values);
        if let Some(old) = previous {
            values.insert(key.to_owned(), old);
        } else {
            values.shift_remove(key);
        }
        false
    }

    fn get_int(&self, key: &str) -> Option<i32> {
        self.typed(key, "i")?.parse::<i32>().ok()
    }

    fn put_int(&self, key: &str, value: i32) {
        self.put_typed(key, "i", &value.to_string());
    }

    fn get_long(&self, key: &str) -> Option<i64> {
        self.typed(key, "l")?.parse::<i64>().ok()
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

/// Encodes records in exact Java `ByteBuffer` big-endian layout:
/// `count(u32_be) || (key_len(u32_be) || utf8_key || val_len(u32_be) || utf8_val)*`.
pub fn encode_records(map: &IndexMap<String, String>) -> Result<Vec<u8>, CryptoError> {
    let total_bytes: usize = 4
        + map
            .iter()
            .map(|(k, v)| 8 + k.len() + v.len())
            .sum::<usize>();
    let mut buf = Vec::with_capacity(total_bytes);
    let count = u32::try_from(map.len())
        .map_err(|_| CryptoError::Crypto("record count exceeds u32".into()))?;
    buf.extend_from_slice(&count.to_be_bytes());
    for (k, v) in map {
        let k_len = u32::try_from(k.len())
            .map_err(|_| CryptoError::Crypto("key exceeds u32".into()))?;
        let v_len = u32::try_from(v.len())
            .map_err(|_| CryptoError::Crypto("value exceeds u32".into()))?;
        buf.extend_from_slice(&k_len.to_be_bytes());
        buf.extend_from_slice(k.as_bytes());
        buf.extend_from_slice(&v_len.to_be_bytes());
        buf.extend_from_slice(v.as_bytes());
    }
    Ok(buf)
}

/// Decodes records from exact Java `ByteBuffer` big-endian layout.
pub fn decode_records(bytes: &[u8]) -> Result<IndexMap<String, String>, CryptoError> {
    if bytes.len() < 4 {
        return Err(CryptoError::UnreadableStore(
            "secure.bin record header truncated".into(),
        ));
    }
    let count = u32::from_be_bytes(bytes[0..4].try_into().unwrap()) as usize;
    let mut offset = 4usize;
    let mut out = IndexMap::with_capacity(count.min(4096));
    for _ in 0..count {
        let k_len = read_u32_be(bytes, &mut offset)? as usize;
        let k_bytes = read_slice(bytes, &mut offset, k_len)?;
        let v_len = read_u32_be(bytes, &mut offset)? as usize;
        let v_bytes = read_slice(bytes, &mut offset, v_len)?;
        let k = std::str::from_utf8(k_bytes)
            .map_err(|_| CryptoError::UnreadableStore("non-UTF8 key in secure store".into()))?;
        let v = std::str::from_utf8(v_bytes)
            .map_err(|_| CryptoError::UnreadableStore("non-UTF8 value in secure store".into()))?;
        out.insert(k.to_string(), v.to_string());
    }
    if offset != bytes.len() {
        return Err(CryptoError::UnreadableStore(
            "trailing bytes in secure.bin record payload".into(),
        ));
    }
    Ok(out)
}

fn read_u32_be(bytes: &[u8], offset: &mut usize) -> Result<u32, CryptoError> {
    let end = offset
        .checked_add(4)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| CryptoError::UnreadableStore("truncated record length".into()))?;
    let val = u32::from_be_bytes(bytes[*offset..end].try_into().unwrap());
    *offset = end;
    Ok(val)
}

fn read_slice<'a>(
    bytes: &'a [u8],
    offset: &mut usize,
    len: usize,
) -> Result<&'a [u8], CryptoError> {
    let end = offset
        .checked_add(len)
        .filter(|&e| e <= bytes.len())
        .ok_or_else(|| CryptoError::UnreadableStore("truncated record payload".into()))?;
    let slice = &bytes[*offset..end];
    *offset = end;
    Ok(slice)
}

fn write_atomically(target: &Path, bytes: &[u8]) -> Result<(), CryptoError> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = target.with_file_name(format!(
        "{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("secure")
    ));
    fs::write(&tmp, bytes)?;

    let tmp_w = to_wide(&tmp);
    let target_w = to_wide(target);
    let mut last_err = None;
    for attempt in 0..4 {
        let ok = unsafe {
            MoveFileExW(
                PCWSTR(tmp_w.as_ptr()),
                PCWSTR(target_w.as_ptr()),
                MOVEFILE_REPLACE_EXISTING,
            )
        };
        if ok.is_ok() {
            return Ok(());
        }
        last_err = ok.err();
        if attempt < 3 {
            std::thread::sleep(Duration::from_millis(25 * (1 << attempt)));
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(CryptoError::Io(std::io::Error::other(format!(
        "MoveFileExW failed: {:?}",
        last_err
    ))))
}

fn to_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn epoch_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
