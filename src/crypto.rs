use std::ffi::c_void;
use std::ptr;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use sha2::{Digest, Sha256};

const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
const VAULT_ENTROPY: &[u8] = b"Rave.Vault.v1";

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        data_in: *const DataBlob,
        data_descr: *const u16,
        optional_entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt_struct: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;

    fn CryptUnprotectData(
        data_in: *const DataBlob,
        data_descr: *mut *mut u16,
        optional_entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt_struct: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
}

fn dpapi_protect(plain: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
    let input = DataBlob {
        cb_data: plain.len() as u32,
        pb_data: plain.as_ptr() as *mut u8,
    };
    let ent = DataBlob {
        cb_data: entropy.len() as u32,
        pb_data: entropy.as_ptr() as *mut u8,
    };
    let mut out = DataBlob {
        cb_data: 0,
        pb_data: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            &ent,
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err("Windows DPAPI could not encrypt the data".to_string());
    }
    let result = if out.pb_data.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec() }
    };
    unsafe {
        if !out.pb_data.is_null() {
            LocalFree(out.pb_data as *mut c_void);
        }
    }
    Ok(result)
}

fn dpapi_unprotect(blob: &[u8], entropy: &[u8]) -> Result<Vec<u8>, String> {
    let input = DataBlob {
        cb_data: blob.len() as u32,
        pb_data: blob.as_ptr() as *mut u8,
    };
    let ent = DataBlob {
        cb_data: entropy.len() as u32,
        pb_data: entropy.as_ptr() as *mut u8,
    };
    let mut out = DataBlob {
        cb_data: 0,
        pb_data: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            &ent,
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err("Windows DPAPI could not decrypt the data for this user".to_string());
    }
    let result = if out.pb_data.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(out.pb_data, out.cb_data as usize).to_vec() }
    };
    unsafe {
        if !out.pb_data.is_null() {
            // Best-effort wipe of the temporary DPAPI output buffer.
            std::slice::from_raw_parts_mut(out.pb_data, out.cb_data as usize).fill(0);
            LocalFree(out.pb_data as *mut c_void);
        }
    }
    Ok(result)
}

pub fn protect_vault(plain: &[u8]) -> Result<Vec<u8>, String> {
    dpapi_protect(plain, VAULT_ENTROPY)
}

pub fn unprotect_vault(blob: &[u8]) -> Result<Vec<u8>, String> {
    dpapi_unprotect(blob, VAULT_ENTROPY)
}

/// Extract Brave/Chromium's AES-256 OSCrypt key from its `Local State` JSON.
/// Brave protects the key with Windows DPAPI. We only unwrap it in memory.
pub fn brave_os_crypt_key(local_state_json: &str) -> Result<Vec<u8>, String> {
    let v: serde_json::Value =
        serde_json::from_str(local_state_json).map_err(|e| format!("Invalid Local State: {e}"))?;
    let encoded = v
        .get("os_crypt")
        .and_then(|o| o.get("encrypted_key"))
        .and_then(|k| k.as_str())
        .ok_or_else(|| "Brave Local State has no os_crypt.encrypted_key".to_string())?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|e| format!("Invalid encrypted_key: {e}"))?;
    if raw.len() < 5 || &raw[..5] != b"DPAPI" {
        return Err("Unsupported os_crypt key format".to_string());
    }
    let key = dpapi_unprotect(&raw[5..], b"")?;
    if key.len() != 32 {
        return Err(format!("Unexpected OSCrypt key length: {}", key.len()));
    }
    Ok(key)
}

fn decrypt_v10(blob: &[u8], key: &[u8]) -> Result<Vec<u8>, String> {
    if blob.len() < 3 + 12 + 16 {
        return Err("Encrypted value is too short".to_string());
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| "Invalid AES key".to_string())?;
    let nonce = Nonce::from_slice(&blob[3..15]);
    let plain = cipher
        .decrypt(nonce, &blob[15..])
        .map_err(|_| "AES-GCM authentication failed".to_string())?;
    Ok(plain)
}

/// Decrypt a Chromium `v10`/`v11` OSCrypt value. Since Chromium 130, login passwords and
/// cookies may be prefixed with SHA-256 of the origin/host; that prefix is stripped here.
pub fn decrypt_os_crypt(
    blob: &[u8],
    key: &[u8],
    context_for_hash: Option<&str>,
) -> Result<Vec<u8>, String> {
    if blob.is_empty() {
        return Err("Empty value".to_string());
    }
    let mut plain = if blob.starts_with(b"v10") || blob.starts_with(b"v11") {
        decrypt_v10(blob, key)?
    } else if blob.starts_with(b"v20") {
        return Err("App-bound (v20) encryption is not supported".to_string());
    } else {
        // Very old Chromium builds encrypted values directly with DPAPI.
        dpapi_unprotect(blob, b"")?
    };

    if let Some(context) = context_for_hash {
        let digest = Sha256::digest(context.as_bytes());
        if plain.len() > 32 && plain[..32] == digest[..] {
            plain.drain(..32);
        }
    }
    Ok(plain)
}

/// Test helper mirroring Chromium's `v10` OSCrypt format.
#[cfg(test)]
pub fn encrypt_v10_for_test(plain: &[u8], key: &[u8]) -> Vec<u8> {
    let cipher = Aes256Gcm::new_from_slice(key).unwrap();
    let nonce_bytes = [7u8; 12];
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ciphertext = cipher.encrypt(nonce, plain).unwrap();
    let mut out = Vec::with_capacity(3 + 12 + ciphertext.len());
    out.extend_from_slice(b"v10");
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip() {
        let secret = b"rave dpapi secret \x00\x01\x02";
        let enc = protect_vault(secret).unwrap();
        assert_ne!(enc, secret);
        let dec = unprotect_vault(&enc).unwrap();
        assert_eq!(dec, secret);
    }

    #[test]
    fn v10_decrypts_and_strips_origin_hash() {
        let key = [9u8; 32];
        let origin = "https://example.test/login";
        let digest = Sha256::digest(origin.as_bytes());
        let mut plain = digest.to_vec();
        plain.extend_from_slice(b"hunter2");
        let blob = encrypt_v10_for_test(&plain, &key);
        let out = decrypt_os_crypt(&blob, &key, Some(origin)).unwrap();
        assert_eq!(out, b"hunter2");

        // Old data without the prefix must still work.
        let old = encrypt_v10_for_test(b"legacy-pass", &key);
        assert_eq!(decrypt_os_crypt(&old, &key, Some(origin)).unwrap(), b"legacy-pass");
    }

    #[test]
    fn v20_is_reported_not_silently_wrong() {
        let blob = b"v20-this-is-not-decryptable-here";
        assert!(decrypt_os_crypt(blob, &[1u8; 32], None).is_err());
    }
}
