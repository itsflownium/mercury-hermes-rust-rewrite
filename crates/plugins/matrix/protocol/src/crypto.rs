//! Controlled loopback crypto envelope. This is not Matrix Olm/Megolm wire crypto;
//! it gives fixtures deterministic authenticated encryption and device evidence.

use crate::sync::DeviceKeys;
use base64::Engine;
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    digest::{SHA256, digest},
    hkdf::{HKDF_SHA256, KeyType, Salt},
    rand::{SecureRandom, SystemRandom},
};
use serde_json::Value;
use std::fmt;

pub const FIXTURE_ALGORITHM: &str = "mercury.fixture.aes256gcm.v1";
pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CryptoError {
    Invalid,
    Decrypt,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Invalid => "invalid encrypted content",
            Self::Decrypt => "encrypted content could not be authenticated",
        })
    }
}

impl std::error::Error for CryptoError {}

struct KeyLen;
impl KeyType for KeyLen {
    fn len(&self) -> usize {
        KEY_LEN
    }
}

/// Derives a fixture key with HKDF-SHA256.
///
/// `domain` is a public domain-separation label, never secret key material.
pub fn derive_key(secret: &[u8], domain: &[u8], info: &[u8]) -> [u8; KEY_LEN] {
    let salt = Salt::new(HKDF_SHA256, domain);
    let prk = salt.extract(secret);
    let mut key = [0u8; KEY_LEN];
    prk.expand(&[info], KeyLen)
        .expect("fixed HKDF output length")
        .fill(&mut key)
        .expect("fixed HKDF output length");
    key
}

/// Connection-scoped key derived from the credential and verified device scope.
pub fn connection_key(
    access_token: &str,
    homeserver: &str,
    user_id: &str,
    device_id: &str,
) -> [u8; KEY_LEN] {
    derive_key(
        access_token.as_bytes(),
        b"mercury-matrix-fixture-connection",
        format!("{homeserver}\n{user_id}\n{device_id}").as_bytes(),
    )
}

pub fn derived_room_session(
    connection_key: &[u8; KEY_LEN],
    room_id: &str,
) -> ([u8; KEY_LEN], String) {
    let key = derive_key(
        connection_key,
        b"mercury-matrix-fixture-room",
        room_id.as_bytes(),
    );
    let fingerprint = digest(&SHA256, key.as_ref());
    let session_id = format!("fx-{}", hex(&fingerprint.as_ref()[..8]));
    (key, session_id)
}

/// Fills a fresh buffer with OS randomness.
pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = std::array::from_fn(|_| 0u8);
    SystemRandom::new().fill(&mut bytes).expect("OS randomness");
    bytes
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    digest(&SHA256, bytes).as_ref().try_into().expect("SHA-256")
}

pub fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

pub fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

pub fn unb64(value: &str) -> Result<Vec<u8>, CryptoError> {
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .map_err(|_| CryptoError::Invalid)
}

pub fn device_fingerprint(keys: &DeviceKeys) -> String {
    let input = format!(
        "{}\n{}\n{}\n{}",
        keys.user_id, keys.device_id, keys.ed25519, keys.curve25519
    );
    hex(&sha256(input.as_bytes()))
}

fn aead_key(key: &[u8; KEY_LEN]) -> Result<LessSafeKey, CryptoError> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| CryptoError::Invalid)
}

pub fn seal(
    key: &[u8; KEY_LEN],
    nonce: [u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let key = aead_key(key)?;
    let mut data = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad),
        &mut data,
    )
    .map_err(|_| CryptoError::Invalid)?;
    Ok(data)
}

pub fn open(
    key: &[u8; KEY_LEN],
    nonce: [u8; NONCE_LEN],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let key = aead_key(key)?;
    let mut data = ciphertext.to_vec();
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut data,
        )
        .map_err(|_| CryptoError::Decrypt)?;
    Ok(plaintext.to_vec())
}

pub fn event_aad(session_id: &str, sender_key: &str, device_id: &str) -> Vec<u8> {
    format!("{session_id}|{sender_key}|{device_id}").into_bytes()
}

pub fn encrypt_event_content(
    key: &[u8; KEY_LEN],
    session_id: &str,
    sender_key: &str,
    device_id: &str,
    content: &Value,
) -> Result<Value, CryptoError> {
    let nonce = random_bytes::<NONCE_LEN>();
    let plaintext = serde_json::to_vec(content).map_err(|_| CryptoError::Invalid)?;
    let sealed = seal(
        key,
        nonce,
        &event_aad(session_id, sender_key, device_id),
        &plaintext,
    )?;
    let mut combined = nonce.to_vec();
    combined.extend_from_slice(&sealed);
    Ok(serde_json::json!({
        "algorithm": FIXTURE_ALGORITHM,
        "sender_key": sender_key,
        "device_id": device_id,
        "session_id": session_id,
        "ciphertext": b64(&combined),
    }))
}

pub fn decrypt_event_content(
    key: &[u8; KEY_LEN],
    content: &Value,
    expected_session: Option<&str>,
    expected_sender_key: Option<&str>,
    expected_device: Option<&str>,
) -> Result<Value, CryptoError> {
    if content.get("algorithm").and_then(Value::as_str) != Some(FIXTURE_ALGORITHM) {
        return Err(CryptoError::Invalid);
    }
    let session_id = content
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(CryptoError::Invalid)?;
    let sender_key = content
        .get("sender_key")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(CryptoError::Invalid)?;
    let device_id = content
        .get("device_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(CryptoError::Invalid)?;
    if expected_session.is_some_and(|expected| expected != session_id)
        || expected_sender_key.is_some_and(|expected| expected != sender_key)
        || expected_device.is_some_and(|expected| expected != device_id)
    {
        return Err(CryptoError::Invalid);
    }
    let combined = unb64(
        content
            .get("ciphertext")
            .and_then(Value::as_str)
            .ok_or(CryptoError::Invalid)?,
    )?;
    if combined.len() <= NONCE_LEN + TAG_LEN {
        return Err(CryptoError::Invalid);
    }
    let (nonce, sealed) = combined.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| CryptoError::Invalid)?;
    let plaintext = open(
        key,
        nonce,
        &event_aad(session_id, sender_key, device_id),
        sealed,
    )?;
    serde_json::from_slice(&plaintext).map_err(|_| CryptoError::Decrypt)
}

/// Encrypted attachment descriptor fields plus ciphertext length for authorization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncryptedAttachment {
    pub key: String,
    pub iv: String,
    pub sha256: String,
    pub ciphertext_len: usize,
}

pub fn encrypt_attachment(
    key: &[u8; KEY_LEN],
    nonce: [u8; NONCE_LEN],
    plaintext: &[u8],
) -> Result<(Vec<u8>, EncryptedAttachment), CryptoError> {
    let sealed = seal(key, nonce, &[], plaintext)?;
    let hash = sha256(&sealed);
    let attachment = EncryptedAttachment {
        key: b64(key),
        iv: b64(&nonce),
        sha256: b64(&hash),
        ciphertext_len: sealed.len(),
    };
    Ok((sealed, attachment))
}

pub fn decrypt_attachment(
    key: &str,
    iv: &str,
    expected_sha256: Option<&str>,
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if let Some(expected) = expected_sha256 {
        let expected = unb64(expected)?;
        if expected.as_slice() != sha256(ciphertext) {
            return Err(CryptoError::Decrypt);
        }
    }
    let key = unb64(key)?;
    let key: [u8; KEY_LEN] = key.try_into().map_err(|_| CryptoError::Invalid)?;
    let nonce = unb64(iv)?;
    let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| CryptoError::Invalid)?;
    open(&key, nonce, &[], ciphertext)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_envelope_binds_session_sender_and_device() {
        let key = connection_key("token", "http://127.0.0.1:1/", "@bot:example.org", "DEV");
        let (room_key, session) = derived_room_session(&key, "!room:example.org");
        let content = json!({"msgtype": "m.text", "body": "secret"});
        let encrypted =
            encrypt_event_content(&room_key, &session, "curve", "DEV", &content).unwrap();
        assert_eq!(
            decrypt_event_content(
                &room_key,
                &encrypted,
                Some(&session),
                Some("curve"),
                Some("DEV")
            )
            .unwrap(),
            content
        );
        assert!(decrypt_event_content(&room_key, &encrypted, Some("other"), None, None).is_err());
        let mut tampered = encrypted.clone();
        let text = tampered["ciphertext"].as_str().unwrap().to_owned();
        tampered["ciphertext"] = json!(format!(
            "{}{}",
            if text.starts_with('A') { 'B' } else { 'A' },
            &text[1..]
        ));
        assert!(decrypt_event_content(&room_key, &tampered, None, None, None).is_err());
    }

    #[test]
    fn attachment_envelope_checks_the_ciphertext_hash() {
        let key = random_bytes::<KEY_LEN>();
        let nonce = random_bytes::<NONCE_LEN>();
        let (ciphertext, descriptor) = encrypt_attachment(&key, nonce, b"payload").unwrap();
        assert_eq!(
            decrypt_attachment(
                &descriptor.key,
                &descriptor.iv,
                Some(&descriptor.sha256),
                &ciphertext
            )
            .unwrap(),
            b"payload"
        );
        let mut bad = ciphertext.clone();
        bad[0] ^= 1;
        assert!(
            decrypt_attachment(
                &descriptor.key,
                &descriptor.iv,
                Some(&descriptor.sha256),
                &bad
            )
            .is_err()
        );
    }

    #[test]
    fn device_fingerprint_is_stable_for_one_verified_identity() {
        let keys = DeviceKeys {
            user_id: "@bot:example.org".into(),
            device_id: "DEV".into(),
            curve25519: "curve".into(),
            ed25519: "ed".into(),
            verified: true,
        };
        assert_eq!(device_fingerprint(&keys), device_fingerprint(&keys.clone()));
        assert_eq!(device_fingerprint(&keys).len(), 64);
    }

    #[test]
    fn connection_and_room_keys_are_stable_and_domain_separated() {
        let key = connection_key(
            "token",
            "https://matrix.example.org",
            "@bot:example.org",
            "DEV",
        );
        assert_eq!(
            key,
            connection_key(
                "token",
                "https://matrix.example.org",
                "@bot:example.org",
                "DEV"
            )
        );
        assert_ne!(
            key,
            connection_key(
                "token",
                "https://other.example.org",
                "@bot:example.org",
                "DEV"
            )
        );
        assert_ne!(
            key,
            connection_key(
                "token",
                "https://matrix.example.org",
                "@other:example.org",
                "DEV"
            )
        );
        assert_ne!(
            key,
            connection_key(
                "token",
                "https://matrix.example.org",
                "@bot:example.org",
                "OTHER"
            )
        );
        let (room, session) = derived_room_session(&key, "!room:example.org");
        let (other_room, other_session) = derived_room_session(&key, "!other:example.org");
        assert_ne!(room, other_room);
        assert_ne!(session, other_session);
        assert!(session.starts_with("fx-"));
        assert_eq!(session, derived_room_session(&key, "!room:example.org").1);
    }

    #[test]
    fn envelope_rejects_a_mismatch_on_any_single_identity_field() {
        let key = connection_key("token", "http://127.0.0.1:1/", "@bot:example.org", "DEV");
        let (room_key, session) = derived_room_session(&key, "!room:example.org");
        let content = json!({"msgtype": "m.text", "body": "secret"});
        let encrypted =
            encrypt_event_content(&room_key, &session, "curve", "DEV", &content).unwrap();
        for (expected_session, expected_sender, expected_device) in [
            (Some(session.as_str()), Some("other"), Some("DEV")),
            (Some(session.as_str()), Some("curve"), Some("other")),
        ] {
            assert!(
                decrypt_event_content(
                    &room_key,
                    &encrypted,
                    expected_session,
                    expected_sender,
                    expected_device
                )
                .is_err(),
                "{expected_session:?} {expected_sender:?} {expected_device:?}"
            );
        }
    }

    #[test]
    fn primitives_report_real_outputs() {
        assert_eq!(
            sha256(b""),
            [
                0xe3, 0xb0, 0xc4, 0x42, 0x98, 0xfc, 0x1c, 0x14, 0x9a, 0xfb, 0xf4, 0xc8, 0x99, 0x6f,
                0xb9, 0x24, 0x27, 0xae, 0x41, 0xe4, 0x64, 0x9b, 0x93, 0x4c, 0xa4, 0x95, 0x99, 0x1b,
                0x78, 0x52, 0xb8, 0x55,
            ]
        );
        assert_eq!(
            event_aad("sess", "sender", "DEV"),
            b"sess|sender|DEV".to_vec()
        );
        assert_eq!(
            format!("{}", CryptoError::Invalid),
            "invalid encrypted content"
        );
        assert_eq!(
            format!("{}", CryptoError::Decrypt),
            "encrypted content could not be authenticated"
        );
    }
}
