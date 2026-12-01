use std::ffi::c_void;
use thiserror::Error;
use windows::Win32::Foundation::{ERROR_INVALID_DATA, HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CryptProtectData, CryptUnprotectData,
};
use windows::core::{PCWSTR, PWSTR};
use zeroize::Zeroizing;

/// Application-specific DPAPI entropy matching Kotlin `DpapiSettings.ENTROPY`.
pub const DPAPI_ENTROPY: &[u8] = b"ca.gestu.app/secure-settings/v1";

const NTE_BAD_DATA_HR: i32 = 0x80090005_u32 as i32;
const WIN32_INVALID_DATA_HR: i32 = 0x8007000D_u32 as i32;
const E_INVALIDARG_HR: i32 = 0x80070057_u32 as i32;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("secure store is unreadable on this account or machine: {0}")]
    UnreadableStore(String),

    #[error("secure store I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("cryptographic failure: {0}")]
    Crypto(String),
}

/// Seals `plaintext` with Windows DPAPI bound to the current user logon + `DPAPI_ENTROPY`.
pub fn dpapi_protect(plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len())
            .map_err(|_| CryptoError::Crypto("plaintext exceeds u32 length".into()))?,
        pbData: plaintext.as_ptr().cast_mut(),
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(DPAPI_ENTROPY.len()).expect("entropy fits in u32"),
        pbData: DPAPI_ENTROPY.as_ptr().cast_mut(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    let desc: Vec<u16> = "Gestu\0".encode_utf16().collect();

    unsafe {
        CryptProtectData(
            &raw mut in_blob,
            PCWSTR(desc.as_ptr()),
            Some(&raw const entropy_blob),
            None,
            None,
            0,
            &raw mut out_blob,
        )
        .map_err(|e| CryptoError::Crypto(format!("CryptProtectData failed: {e}")))?;

        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let sealed = slice.to_vec();
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast::<c_void>())));
        Ok(sealed)
    }
}

/// Unseals DPAPI-protected `sealed` bytes using `DPAPI_ENTROPY`.
pub fn dpapi_unprotect(sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if sealed.is_empty() {
        return Err(CryptoError::UnreadableStore("empty sealed key".into()));
    }
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(sealed.len())
            .map_err(|_| CryptoError::UnreadableStore("sealed blob too large".into()))?,
        pbData: sealed.as_ptr().cast_mut(),
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(DPAPI_ENTROPY.len()).expect("entropy fits in u32"),
        pbData: DPAPI_ENTROPY.as_ptr().cast_mut(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    let mut desc_ptr = PWSTR::null();

    unsafe {
        let res = CryptUnprotectData(
            &raw mut in_blob,
            Some(&raw mut desc_ptr),
            Some(&raw const entropy_blob),
            None,
            None,
            0,
            &raw mut out_blob,
        );
        if !desc_ptr.is_null() {
            let _ = LocalFree(Some(HLOCAL(desc_ptr.as_ptr().cast::<c_void>())));
        }
        if let Err(err) = res {
            let code = err.code().0;
            let is_permanent = code == ERROR_INVALID_DATA.0 as i32
                || code == NTE_BAD_DATA_HR
                || code == WIN32_INVALID_DATA_HR
                || code == E_INVALIDARG_HR;
            if is_permanent {
                return Err(CryptoError::UnreadableStore(format!(
                    "DPAPI refused the sealed key: {err}"
                )));
            }
            return Err(CryptoError::Io(std::io::Error::other(format!(
                "DPAPI transient error: {err}"
            ))));
        }

        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let mut plain = Zeroizing::new(slice.to_vec());
        windows_zero_slice(out_blob.pbData, out_blob.cbData as usize);
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast::<c_void>())));
        // Ensure zeroize wraps the live allocation.
        let _ = &mut plain;
        Ok(plain)
    }
}

unsafe fn windows_zero_slice(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        unsafe {
            std::ptr::write_bytes(ptr, 0, len);
        }
    }
}
