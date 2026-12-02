use aes::Aes128;
use anyhow::{Context as _, Result, anyhow, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cbc::cipher::{BlockDecryptMut as _, KeyIvInit as _, block_padding::Pkcs7};
use sha1::Sha1;
use sqlez::connection::Connection;
use std::path::{Path, PathBuf};

type Aes128CbcDecryptor = cbc::Decryptor<Aes128>;

const ENCRYPTED_VALUE_PREFIX: &str = "cursor-safe-storage:v1:";
const ACCESS_TOKEN_KEY: &str = "cursorAuth/accessToken";
const PBKDF2_SALT: &[u8] = b"saltysalt";
const PBKDF2_ITERATIONS: u32 = 1003;
const KEY_LENGTH: usize = 16;
const IV: [u8; 16] = [b' '; 16];
const VERSION_PREFIX_LENGTH: usize = 3;

pub fn cursor_state_database_path() -> Option<PathBuf> {
    Some(
        dirs::config_dir()?
            .join("Cursor")
            .join("User")
            .join("globalStorage")
            .join("state.vscdb"),
    )
}

pub fn retrieve_cursor_bearer_token(safe_storage_key: &str) -> Result<String> {
    let safe_storage_key = safe_storage_key.trim();
    if safe_storage_key.is_empty() {
        bail!("Enter your Cursor Safe Storage key first");
    }
    let database_path = cursor_state_database_path()
        .ok_or_else(|| anyhow!("Could not determine Cursor's configuration directory"))?;
    if !database_path.exists() {
        bail!("Cursor's state database was not found at {database_path:?}");
    }
    let stored_value = read_stored_access_token(&database_path)?;
    decode_stored_access_token(&stored_value, safe_storage_key)
}

fn read_stored_access_token(database_path: &Path) -> Result<Vec<u8>> {
    let scratch_directory =
        std::env::temp_dir().join(format!("zed-cursor-state-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch_directory)
        .context("Failed to create a scratch directory for Cursor's state database")?;
    let result = read_stored_access_token_from_copy(database_path, &scratch_directory);
    std::fs::remove_dir_all(&scratch_directory).ok();
    result
}

fn read_stored_access_token_from_copy(
    database_path: &Path,
    scratch_directory: &Path,
) -> Result<Vec<u8>> {
    let copied_path = scratch_directory.join("state.vscdb");
    std::fs::copy(database_path, &copied_path)
        .with_context(|| format!("Failed to copy {database_path:?}"))?;
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = database_path.as_os_str().to_owned();
        sidecar.push(suffix);
        let sidecar = PathBuf::from(sidecar);
        if sidecar.exists() {
            let mut target = copied_path.as_os_str().to_owned();
            target.push(suffix);
            std::fs::copy(&sidecar, PathBuf::from(target)).ok();
        }
    }

    let connection = Connection::open_file(
        copied_path
            .to_str()
            .ok_or_else(|| anyhow!("Scratch database path is not valid UTF-8"))?,
    );
    let mut select = connection
        .select_row_bound::<&str, Vec<u8>>("SELECT value FROM ItemTable WHERE key = ?")
        .context("Failed to query Cursor's state database")?;
    select(ACCESS_TOKEN_KEY)?
        .ok_or_else(|| anyhow!("No {ACCESS_TOKEN_KEY} entry found. Are you logged in to Cursor?"))
}

pub(crate) fn decode_stored_access_token(
    stored_value: &[u8],
    safe_storage_key: &str,
) -> Result<String> {
    let text = std::str::from_utf8(stored_value)
        .context("Stored access token is not valid UTF-8")?
        .trim();
    let text = match serde_json::from_str::<String>(text) {
        Ok(unquoted) => unquoted,
        Err(_) => text.to_string(),
    };
    let text = text.trim();

    match text.strip_prefix(ENCRYPTED_VALUE_PREFIX) {
        Some(encoded) => decrypt_safe_storage_payload(encoded, safe_storage_key),
        None if looks_like_jwt(text) => Ok(text.to_string()),
        None => bail!("The stored access token is in an unrecognized format"),
    }
}

fn looks_like_jwt(text: &str) -> bool {
    text.split('.').count() == 3 && !text.contains(char::is_whitespace)
}

fn decrypt_safe_storage_payload(encoded: &str, safe_storage_key: &str) -> Result<String> {
    let payload = STANDARD
        .decode(encoded.trim())
        .context("Stored access token is not valid base64")?;
    let Some(ciphertext) = payload.get(VERSION_PREFIX_LENGTH..) else {
        bail!("Stored access token is too short");
    };

    let mut key = [0u8; KEY_LENGTH];
    pbkdf2::pbkdf2_hmac::<Sha1>(
        safe_storage_key.as_bytes(),
        PBKDF2_SALT,
        PBKDF2_ITERATIONS,
        &mut key,
    );

    let mut buffer = ciphertext.to_vec();
    let plaintext = Aes128CbcDecryptor::new(&key.into(), &IV.into())
        .decrypt_padded_mut::<Pkcs7>(&mut buffer)
        .map_err(|_| anyhow!("Failed to decrypt the access token. Is the Safe Storage key correct?"))?;
    let token = String::from_utf8(plaintext.to_vec())
        .map_err(|_| anyhow!("Decrypted data is not valid text. Is the Safe Storage key correct?"))?;
    Ok(token.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cbc::cipher::BlockEncryptMut as _;

    type Aes128CbcEncryptor = cbc::Encryptor<Aes128>;

    fn encrypt_for_test(token: &str, safe_storage_key: &str) -> String {
        let mut key = [0u8; KEY_LENGTH];
        pbkdf2::pbkdf2_hmac::<Sha1>(
            safe_storage_key.as_bytes(),
            PBKDF2_SALT,
            PBKDF2_ITERATIONS,
            &mut key,
        );
        let mut buffer = vec![0u8; token.len() + 16];
        buffer[..token.len()].copy_from_slice(token.as_bytes());
        let ciphertext = Aes128CbcEncryptor::new(&key.into(), &IV.into())
            .encrypt_padded_mut::<Pkcs7>(&mut buffer, token.len())
            .unwrap()
            .to_vec();
        let mut payload = b"v10".to_vec();
        payload.extend(ciphertext);
        format!("{ENCRYPTED_VALUE_PREFIX}{}", STANDARD.encode(payload))
    }

    #[test]
    fn decrypts_a_safe_storage_value() {
        let stored = encrypt_for_test("header.payload.signature", "correct horse");
        let token = decode_stored_access_token(stored.as_bytes(), "correct horse").unwrap();
        assert_eq!(token, "header.payload.signature");
    }

    #[test]
    fn decrypts_a_json_quoted_value() {
        let stored = serde_json::to_string(&encrypt_for_test("a.b.c", "key")).unwrap();
        assert_eq!(
            decode_stored_access_token(stored.as_bytes(), "key").unwrap(),
            "a.b.c"
        );
    }

    #[test]
    fn rejects_the_wrong_key() {
        let stored = encrypt_for_test("a.b.c", "key");
        let result = decode_stored_access_token(stored.as_bytes(), "other key");
        assert!(result.is_err() || result.unwrap() != "a.b.c");
    }

    #[test]
    fn passes_plaintext_tokens_through() {
        assert_eq!(
            decode_stored_access_token(b"a.b.c", "key").unwrap(),
            "a.b.c"
        );
    }

    #[test]
    fn rejects_unrecognized_values() {
        assert!(decode_stored_access_token(b"not a token", "key").is_err());
    }
}
