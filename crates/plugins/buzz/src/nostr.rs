use k256::schnorr::{Signature, SigningKey, VerifyingKey};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const AUTH_KIND: u64 = 22_242;
pub const CHAT_KIND: u64 = 9;
pub const FORUM_POST_KIND: u64 = 45_001;
pub const FORUM_COMMENT_KIND: u64 = 45_003;
pub const MEMBERSHIP_KINDS: [u64; 2] = [44_100, 44_101];

const MAX_CONTENT: usize = 1024 * 1024;
const MAX_TAGS: usize = 512;
const MAX_TAG_FIELDS: usize = 32;
const MAX_TAG_FIELD: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub pubkey: String,
    pub created_at: i64,
    pub kind: u64,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

fn parse_tags(tags_value: &[Value]) -> Option<Vec<Vec<String>>> {
    if tags_value.len() > MAX_TAGS {
        return None;
    }
    let mut tags = Vec::with_capacity(tags_value.len());
    for tag in tags_value {
        let fields = tag.as_array()?;
        if fields.len() > MAX_TAG_FIELDS {
            return None;
        }
        let mut parsed = Vec::with_capacity(fields.len());
        for field in fields {
            let text = field.as_str()?;
            if text.len() > MAX_TAG_FIELD || text.chars().any(char::is_control) {
                return None;
            }
            parsed.push(text.to_owned());
        }
        tags.push(parsed);
    }
    Some(tags)
}

impl Event {
    pub fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let id = object.get("id")?.as_str()?;
        let pubkey = object.get("pubkey")?.as_str()?;
        let created_at = object.get("created_at")?.as_i64()?;
        let kind = object.get("kind")?.as_u64()?;
        let content = object.get("content")?.as_str()?;
        let sig = object.get("sig")?.as_str()?;
        if created_at < 0
            || content.len() > MAX_CONTENT
            || !valid_hex(id, 64)
            || !valid_hex(pubkey, 64)
            || !valid_hex(sig, 128)
        {
            return None;
        }
        let tags = parse_tags(object.get("tags")?.as_array()?)?;
        Some(Self {
            id: id.to_ascii_lowercase(),
            pubkey: pubkey.to_ascii_lowercase(),
            created_at,
            kind,
            tags,
            content: content.to_owned(),
            sig: sig.to_ascii_lowercase(),
        })
    }

    pub fn tag(&self, name: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|tag| tag.first().is_some_and(|key| key == name))
            .and_then(|tag| tag.get(1))
            .map(String::as_str)
    }

    pub fn tags_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a [String]> + 'a {
        self.tags
            .iter()
            .filter(move |tag| tag.first().is_some_and(|key| key == name))
            .map(Vec::as_slice)
    }

    pub fn id(&self) -> Result<[u8; 32], EventError> {
        let raw = hex_decode(&self.id, 32).ok_or(EventError::InvalidId)?;
        raw.try_into().map_err(|_| EventError::InvalidId)
    }

    pub fn verify(&self) -> Result<(), EventError> {
        let computed = event_id(
            &self.pubkey,
            self.created_at,
            self.kind,
            &self.tags,
            &self.content,
        )?;
        let stored = self.id()?;
        if computed != stored {
            return Err(EventError::InvalidId);
        }
        let public = hex_decode(&self.pubkey, 32).ok_or(EventError::InvalidPubkey)?;
        let verifying = VerifyingKey::from_slice(&public).map_err(|_| EventError::InvalidPubkey)?;
        let signature_bytes = hex_decode(&self.sig, 64).ok_or(EventError::InvalidSignature)?;
        let signature =
            Signature::from_slice(&signature_bytes).map_err(|_| EventError::InvalidSignature)?;
        verifying
            .verify_raw(&computed, &signature)
            .map_err(|_| EventError::InvalidSignature)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EventError {
    InvalidId,
    InvalidPubkey,
    InvalidSignature,
    Encoding,
}

pub struct Signer {
    key: SigningKey,
}

impl Signer {
    pub fn from_secret(secret: &str) -> Result<Self, String> {
        let bytes = parse_private_key(secret)?;
        let key =
            SigningKey::from_slice(&bytes).map_err(|_| "Invalid Buzz private key".to_owned())?;
        Ok(Self { key })
    }

    pub fn public_key(&self) -> String {
        hex_encode(self.key.verifying_key().to_bytes().as_slice())
    }

    pub fn sign_event(
        &self,
        created_at: i64,
        kind: u64,
        tags: Vec<Vec<String>>,
        content: String,
    ) -> Result<Event, EventError> {
        if created_at < 0 || content.len() > MAX_CONTENT || tags.len() > MAX_TAGS {
            return Err(EventError::Encoding);
        }
        let pubkey = self.public_key();
        let id = event_id(&pubkey, created_at, kind, &tags, &content)?;
        let signature = self
            .key
            .sign_raw(&id, &[0u8; 32])
            .map_err(|_| EventError::Encoding)?;
        Ok(Event {
            id: hex_encode(&id),
            pubkey,
            created_at,
            kind,
            tags,
            content,
            sig: hex_encode(&signature.to_bytes()),
        })
    }

    pub fn auth_event(
        &self,
        challenge: &str,
        relay_url: &str,
        auth_tag: Option<&[String]>,
        created_at: i64,
    ) -> Result<Event, EventError> {
        let mut tags = vec![
            vec!["relay".to_owned(), relay_url.to_owned()],
            vec!["challenge".to_owned(), challenge.to_owned()],
        ];
        if let Some(tag) = auth_tag {
            tags.push(tag.to_vec());
        }
        self.sign_event(created_at, AUTH_KIND, tags, String::new())
    }
}

pub fn event_id(
    pubkey: &str,
    created_at: i64,
    kind: u64,
    tags: &[Vec<String>],
    content: &str,
) -> Result<[u8; 32], EventError> {
    let serialized = serde_json::to_vec(&(0, pubkey, created_at, kind, tags, content))
        .map_err(|_| EventError::Encoding)?;
    let hash = digest(&SHA256, &serialized);
    let mut id = [0u8; 32];
    id.copy_from_slice(hash.as_ref());
    Ok(id)
}

pub fn parse_private_key(value: &str) -> Result<Vec<u8>, String> {
    let value = value.trim();
    if value.len() == 64 {
        return hex_decode(value, 32).ok_or_else(|| "Invalid Buzz private key".to_owned());
    }
    if value.starts_with("nsec1") {
        let (hrp, bytes) =
            bech32_decode(value).ok_or_else(|| "Invalid Buzz nsec key".to_owned())?;
        if hrp != "nsec" || bytes.len() != 32 {
            return Err("Invalid Buzz nsec key".to_owned());
        }
        return Ok(bytes);
    }
    Err("Buzz private key must be 64 hex characters or an nsec key".to_owned())
}

pub fn normalize_pubkey(value: &str) -> Result<String, String> {
    let value = value.trim();
    if valid_hex(value, 64) {
        return Ok(value.to_ascii_lowercase());
    }
    if value.starts_with("npub1") {
        let (hrp, bytes) =
            bech32_decode(value).ok_or_else(|| "Invalid Buzz npub key".to_owned())?;
        if hrp != "npub" || bytes.len() != 32 {
            return Err("Invalid Buzz npub key".to_owned());
        }
        return Ok(hex_encode(&bytes));
    }
    Err("Buzz public key must be 64 hex characters or an npub key".to_owned())
}

pub fn npub(pubkey: &str) -> Option<String> {
    let bytes = hex_decode(pubkey, 32)?;
    bech32_encode("npub", &bytes)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}

pub fn hex_decode(value: &str, expected: usize) -> Option<Vec<u8>> {
    if value.len() != expected * 2 {
        return None;
    }
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(expected);
    for pair in bytes.as_chunks::<2>().0 {
        let high = hex_digit(pair[0])?;
        let low = hex_digit(pair[1])?;
        output.push((high << 4) | low);
    }
    Some(output)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn valid_hex(value: &str, expected_chars: usize) -> bool {
    value.len() == expected_chars && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

const BECH32: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

fn polymod(values: &[u8]) -> u32 {
    const GENERATOR: [u32; 5] = [
        0x3b6a_57b2,
        0x2650_8e6d,
        0x1ea1_19fa,
        0x3d42_33dd,
        0x2a14_62b3,
    ];
    let mut checksum = 1u32;
    for value in values {
        let top = checksum >> 25;
        checksum = ((checksum & 0x01ff_ffff) << 5) ^ u32::from(*value);
        for (index, generator) in GENERATOR.iter().enumerate() {
            if (top >> index) & 1 == 1 {
                checksum ^= generator;
            }
        }
    }
    checksum
}

fn hrp_expand(hrp: &str) -> Vec<u8> {
    let mut values: Vec<u8> = hrp.bytes().map(|byte| byte >> 5).collect();
    values.push(0);
    values.extend(hrp.bytes().map(|byte| byte & 31));
    values
}

fn create_checksum(hrp: &str, data: &[u8]) -> Vec<u8> {
    let mut values = hrp_expand(hrp);
    values.extend_from_slice(data);
    values.extend_from_slice(&[0; 6]);
    let modulus = polymod(&values) ^ 1;
    (0..6)
        .map(|index| ((modulus >> (5 * (5 - index))) & 31) as u8)
        .collect()
}

fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Option<Vec<u8>> {
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    let mut output = Vec::new();
    let max_value = (1u32 << to) - 1;
    for value in data {
        let value = u32::from(*value);
        if value >> from != 0 {
            return None;
        }
        accumulator = (accumulator << from) | value;
        bits += from;
        while bits >= to {
            bits -= to;
            output.push(((accumulator >> bits) & max_value) as u8);
        }
    }
    if pad {
        if bits > 0 {
            output.push(((accumulator << (to - bits)) & max_value) as u8);
        }
    } else if bits >= from || ((accumulator << (to - bits)) & max_value) != 0 {
        return None;
    }
    Some(output)
}

pub fn bech32_decode(value: &str) -> Option<(String, Vec<u8>)> {
    if value.len() > 128 || value.bytes().any(|byte| !byte.is_ascii()) {
        return None;
    }
    if value.bytes().any(|byte| byte.is_ascii_uppercase())
        && value.bytes().any(|byte| byte.is_ascii_lowercase())
    {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    let separator = lower.rfind('1')?;
    let hrp = &lower[..separator];
    let data_part = &lower[separator + 1..];
    if hrp.is_empty() || data_part.len() < 6 {
        return None;
    }
    let mut data = Vec::with_capacity(data_part.len());
    for byte in data_part.bytes() {
        data.push(BECH32.iter().position(|candidate| *candidate == byte)? as u8);
    }
    let mut values = hrp_expand(hrp);
    values.extend_from_slice(&data);
    if polymod(&values) != 1 {
        return None;
    }
    let payload = &data[..data.len() - 6];
    Some((hrp.to_owned(), convert_bits(payload, 5, 8, false)?))
}

pub fn bech32_encode(hrp: &str, bytes: &[u8]) -> Option<String> {
    let data = convert_bits(bytes, 8, 5, true)?;
    let checksum = create_checksum(hrp, &data);
    let mut output = String::with_capacity(hrp.len() + 1 + data.len() + 6);
    output.push_str(hrp);
    output.push('1');
    for value in data.into_iter().chain(checksum) {
        output.push(BECH32[value as usize] as char);
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bip340_vector_zero_signs_and_verifies() {
        let secret = "00".repeat(31) + "03";
        let signer = Signer::from_secret(&secret).unwrap();
        assert_eq!(
            signer.public_key(),
            "f9308a019258c31049344f85f89d5229b531c845836f99b08601f113bce036f9"
        );
        let event = signer
            .sign_event(1_700_000_000, CHAT_KIND, vec![], "hello".into())
            .unwrap();
        event.verify().unwrap();
        let mut tampered = event.clone();
        tampered.content = "goodbye".into();
        assert_eq!(tampered.verify(), Err(EventError::InvalidId));
        let mut bad_sig = event.clone();
        bad_sig.sig.replace_range(0..2, "00");
        assert_eq!(bad_sig.verify(), Err(EventError::InvalidSignature));
    }

    #[test]
    fn bech32_npub_and_nsec_round_trip() {
        let secret = "00".repeat(31) + "03";
        let signer = Signer::from_secret(&secret).unwrap();
        let npub = npub(&signer.public_key()).unwrap();
        assert_eq!(normalize_pubkey(&npub).unwrap(), signer.public_key());
        let nsec = bech32_encode("nsec", &hex_decode(&secret, 32).unwrap()).unwrap();
        let parsed = Signer::from_secret(&nsec).unwrap();
        assert_eq!(parsed.public_key(), signer.public_key());
        assert!(Signer::from_secret("not-a-key").is_err());
    }
}
