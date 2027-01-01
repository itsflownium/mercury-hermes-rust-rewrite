use crate::{Connection, api::ApiError, state};
use mercury_gateway_core::messaging::Ingress;
use mercury_matrix_protocol::{
    crypto::{
        self as fixture, CryptoError, KEY_LEN, decrypt_event_content, derived_room_session,
        encrypt_event_content,
    },
    events,
};
use serde_json::Value;

pub enum EventKey {
    Key([u8; KEY_LEN], String),
    Missing,
    UntrustedDevice(&'static str),
}

pub fn key_bytes(key_b64: &str) -> Option<[u8; KEY_LEN]> {
    fixture::unb64(key_b64).ok()?.try_into().ok()
}

pub fn derived_key(connection: &Connection, room_id: &str) -> ([u8; KEY_LEN], String) {
    derived_room_session(&connection.connection_key, room_id)
}

pub fn encrypt_content(
    key: &[u8; KEY_LEN],
    session_id: &str,
    sender_key: &str,
    device_id: &str,
    content: &Value,
) -> Result<Value, CryptoError> {
    encrypt_event_content(key, session_id, sender_key, device_id, content)
}

pub async fn resolve_event_key(
    connection: &Connection,
    ingress: &Ingress,
    room_id: &str,
    sender: &str,
    content: &Value,
    cancel: &tokio_util::sync::CancellationToken,
) -> EventKey {
    let Some(session_id) = content.get("session_id").and_then(Value::as_str) else {
        return EventKey::UntrustedDevice("invalid_ciphertext");
    };
    let Some(sender_key) = content.get("sender_key").and_then(Value::as_str) else {
        return EventKey::UntrustedDevice("invalid_ciphertext");
    };
    let Some(device_id) = content.get("device_id").and_then(Value::as_str) else {
        return EventKey::UntrustedDevice("invalid_ciphertext");
    };
    let device = match state::device(ingress, sender, device_id) {
        Ok(Some(device)) => Some(device),
        Ok(None) => match connection
            .api
            .keys_query(&[sender.to_owned()], cancel)
            .await
        {
            Ok(response) => {
                let keys = mercury_matrix_protocol::events::parse_device_keys(
                    &response, sender, device_id,
                );
                if let Some(keys) = &keys {
                    let _ = state::store_device(ingress, keys);
                }
                keys
            }
            Err(_) => None,
        },
        Err(_) => None,
    };
    let Some(device) = device else {
        return EventKey::UntrustedDevice("unknown_device");
    };
    if device.curve25519 != sender_key {
        return EventKey::UntrustedDevice("sender_key_mismatch");
    }
    if connection.settings.trust_policy == crate::TrustPolicy::Verified && !device.verified {
        return EventKey::UntrustedDevice("unverified_device");
    }
    let (derived_key, derived_session) = derived_key(connection, room_id);
    if session_id == derived_session {
        return EventKey::Key(derived_key, session_id.to_owned());
    }
    let key = match state::room_key(ingress, room_id, session_id) {
        Ok(Some(key_b64)) => key_bytes(&key_b64),
        _ => None,
    };
    match key {
        Some(key) => EventKey::Key(key, session_id.to_owned()),
        None => EventKey::Missing,
    }
}

pub fn decrypt_content(
    key: &[u8; KEY_LEN],
    session_id: &str,
    content: &Value,
) -> Result<Value, CryptoError> {
    let sender_key = content
        .get("sender_key")
        .and_then(Value::as_str)
        .ok_or(CryptoError::Invalid)?;
    let device_id = content
        .get("device_id")
        .and_then(Value::as_str)
        .ok_or(CryptoError::Invalid)?;
    decrypt_event_content(
        key,
        content,
        Some(session_id),
        Some(sender_key),
        Some(device_id),
    )
}

pub fn decrypt_attachment(
    file: &events::EncryptedFile,
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    fixture::decrypt_attachment(&file.key, &file.iv, file.sha256.as_deref(), ciphertext)
}

pub fn encrypt_attachment(
    key: &[u8; KEY_LEN],
    nonce: [u8; fixture::NONCE_LEN],
    plaintext: &[u8],
) -> Result<(Vec<u8>, fixture::EncryptedAttachment), CryptoError> {
    fixture::encrypt_attachment(key, nonce, plaintext)
}

pub fn attachment_key(connection: &Connection, delivery_id: &str, part: u32) -> [u8; KEY_LEN] {
    fixture::derive_key(
        &connection.connection_key,
        b"mercury-matrix-fixture-attachment",
        format!("{delivery_id}:{part}").as_bytes(),
    )
}

pub fn attachment_nonce(delivery_id: &str, part: u32, index: usize) -> [u8; fixture::NONCE_LEN] {
    let digest = fixture::sha256(format!("{delivery_id}:{part}:{index}").as_bytes());
    digest[..fixture::NONCE_LEN]
        .try_into()
        .expect("nonce length")
}

pub fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '"' | '\'') {
                '_'
            } else {
                ch
            }
        })
        .take(128)
        .collect();
    let mut bounded = cleaned.replace("..", "");
    while bounded.contains("..") {
        bounded = bounded.replace("..", "");
    }
    let mut collapsed = String::with_capacity(bounded.len());
    let mut previous_underscore = false;
    for ch in bounded.chars() {
        if ch == '_' {
            if !previous_underscore {
                collapsed.push(ch);
            }
            previous_underscore = true;
        } else {
            previous_underscore = false;
            collapsed.push(ch);
        }
    }
    let trimmed = collapsed.trim().trim_matches('.').to_owned();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "attachment".to_owned()
    } else {
        trimmed
    }
}

pub fn fingerprint(keys: &mercury_matrix_protocol::sync::DeviceKeys) -> String {
    fixture::device_fingerprint(keys)
}

pub fn connection_key(
    token: &str,
    homeserver: &str,
    user_id: &str,
    device_id: &str,
) -> [u8; KEY_LEN] {
    fixture::connection_key(token, homeserver, user_id, device_id)
}

pub fn request_hash(room_id: &str, event_type: &str, content: &Value) -> String {
    fixture::hex(&fixture::sha256(
        format!("{room_id}\n{event_type}\n{content}").as_bytes(),
    ))
}

pub fn map_api_error(error: ApiError) -> mercury_gateway_core::messaging::ConnectionFailure {
    use mercury_gateway_core::messaging::ConnectionFailure;
    match error {
        ApiError::Cancelled => ConnectionFailure::Stopped,
        ApiError::Credentials => ConnectionFailure::Credentials,
        ApiError::Configuration | ApiError::Invalid => ConnectionFailure::Configuration,
        ApiError::Forbidden | ApiError::NotFound => ConnectionFailure::Configuration,
        ApiError::RateLimited { .. } | ApiError::Retryable | ApiError::Uncertain => {
            ConnectionFailure::Retryable
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mercury_matrix_protocol::crypto as fixture_crypto;

    #[test]
    fn attachment_material_is_derived_from_delivery_identity() {
        let connection = crate::unit::test_connection();
        let key = attachment_key(&connection, "delivery-7", 2);
        assert_ne!(key, [0; KEY_LEN]);
        let expected = fixture_crypto::derive_key(
            &connection.connection_key,
            b"mercury-matrix-fixture-attachment",
            b"delivery-7:2",
        );
        assert_eq!(key, expected);
        assert_ne!(attachment_key(&connection, "delivery-8", 2), key);

        let nonce = attachment_nonce("delivery-7", 2, 0);
        assert_ne!(nonce, [0; fixture_crypto::NONCE_LEN]);
        let digest = fixture_crypto::sha256(b"delivery-7:2:0");
        assert_eq!(&nonce[..], &digest[..fixture_crypto::NONCE_LEN]);
        assert_ne!(attachment_nonce("delivery-7", 2, 1), nonce);
    }
}
