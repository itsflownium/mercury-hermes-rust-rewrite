use aes::{
    Aes128,
    cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray},
};
use base64::Engine as _;
use md5::{Digest, Md5};
use mercury_gateway_core::messaging::media::valid_name;
use reqwest::Url;
use serde_json::{Value, json};

pub const MAX_MEDIA: usize = 20 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MediaKind {
    Image,
    Video,
    File,
    Voice,
}

#[derive(Clone, Debug)]
pub struct InboundMedia {
    pub name: String,
    pub url: Option<String>,
    pub query_param: Option<String>,
    pub key: Option<String>,
    pub plaintext_size: Option<usize>,
    pub transcript: Option<String>,
}

impl InboundMedia {
    pub fn resolve_url(&self, cdn_origin: &Url) -> Option<Url> {
        if let Some(full) = &self.url {
            return cdn_url(cdn_origin, full);
        }
        let param = self.query_param.as_deref()?;
        let base = cdn_origin.as_str().trim_end_matches('/');
        let mut url = Url::parse(&format!("{base}/download")).ok()?;
        url.query_pairs_mut()
            .append_pair("encrypted_query_param", param);
        Some(url)
    }
}

pub fn parse_item(item: &Value, index: usize) -> Option<InboundMedia> {
    let kind = match item["type"].as_i64()? {
        2 => MediaKind::Image,
        3 => MediaKind::Voice,
        4 => MediaKind::File,
        5 => MediaKind::Video,
        _ => return None,
    };
    let (body, fallback) = match kind {
        MediaKind::Image => (&item["image_item"], format!("image-{index}.png")),
        MediaKind::Voice => (&item["voice_item"], format!("voice-{index}.silk")),
        MediaKind::File => (&item["file_item"], format!("file-{index}.bin")),
        MediaKind::Video => (&item["video_item"], format!("video-{index}.mp4")),
    };
    let media = &body["media"];
    let url = media["full_url"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let query_param = media["encrypt_query_param"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if url.is_none() && query_param.is_none() {
        return None;
    }
    let key = match kind {
        MediaKind::Image => body["aeskey"]
            .as_str()
            .filter(|value| !value.is_empty())
            .or_else(|| media["aes_key"].as_str().filter(|value| !value.is_empty()))
            .map(str::to_owned),
        _ => media["aes_key"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    };
    if key.is_none() && kind != MediaKind::Image {
        return None;
    }
    let name = match kind {
        MediaKind::File => body["file_name"]
            .as_str()
            .filter(|value| valid_name(value))
            .map(str::to_owned)
            .unwrap_or(fallback),
        _ => fallback,
    };
    let plaintext_size = match kind {
        MediaKind::File => body["len"]
            .as_str()
            .and_then(|value| value.parse::<usize>().ok())
            .or_else(|| {
                body["len"]
                    .as_u64()
                    .and_then(|value| usize::try_from(value).ok())
            }),
        _ => None,
    };
    let transcript = (kind == MediaKind::Voice)
        .then(|| body["text"].as_str().filter(|value| !value.is_empty()))
        .flatten()
        .map(str::to_owned);
    Some(InboundMedia {
        name,
        url,
        query_param,
        key,
        plaintext_size,
        transcript,
    })
}

pub fn encrypt(plaintext: &[u8], key: &[u8; 16]) -> Vec<u8> {
    let cipher = Aes128::new_from_slice(key).expect("fixed AES-128 key length");
    let pad = 16 - (plaintext.len() % 16);
    let mut data = plaintext.to_vec();
    data.extend(std::iter::repeat_n(pad as u8, pad));
    for chunk in data.chunks_exact_mut(16) {
        let mut block = GenericArray::clone_from_slice(chunk);
        cipher.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
    }
    data
}

pub fn decrypt(ciphertext: &[u8], key: &str) -> Option<Vec<u8>> {
    let key = decode_key(key)?;
    if !ciphertext.len().is_multiple_of(16) {
        return None;
    }
    let cipher = Aes128::new_from_slice(&key).ok()?;
    let mut data = ciphertext.to_vec();
    for chunk in data.chunks_exact_mut(16) {
        let mut block = GenericArray::clone_from_slice(chunk);
        cipher.decrypt_block(&mut block);
        chunk.copy_from_slice(&block);
    }
    strip_padding(data)
}

fn strip_padding(mut data: Vec<u8>) -> Option<Vec<u8>> {
    let pad = *data.last()?;
    if !(1..=16).contains(&pad) || !data.ends_with(&vec![pad; usize::from(pad)]) {
        return None;
    }
    data.truncate(data.len() - usize::from(pad));
    Some(data)
}

pub fn decode_key(value: &str) -> Option<[u8; 16]> {
    let value = value.trim();
    if value.len() == 32
        && let Ok(bytes) = hex::decode(value)
        && bytes.len() == 16
    {
        return bytes.try_into().ok();
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()?;
    if decoded.len() == 16 {
        return decoded.try_into().ok();
    }
    if decoded.len() == 32
        && let Ok(text) = std::str::from_utf8(&decoded)
        && let Ok(bytes) = hex::decode(text)
        && bytes.len() == 16
    {
        return bytes.try_into().ok();
    }
    None
}

pub fn encode_key(key: &[u8; 16]) -> String {
    base64::engine::general_purpose::STANDARD.encode(hex::encode(key))
}

pub fn md5_hex(bytes: &[u8]) -> String {
    hex::encode(Md5::digest(bytes))
}

pub fn media_type_for_name(name: &str) -> u8 {
    let extension = name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => 1,
        "mp4" | "mov" | "m4v" | "webm" => 2,
        "silk" | "amr" | "wav" | "mp3" | "ogg" | "opus" => 4,
        _ => 3,
    }
}

pub fn media_item(
    media_type: u8,
    name: &str,
    plaintext_len: usize,
    cipher_len: usize,
    param: &str,
    key: &[u8; 16],
) -> Value {
    let media = json!({
        "encrypt_query_param": param,
        "aes_key": encode_key(key),
        "encrypt_type": 1,
    });
    match media_type {
        1 => json!({
            "type": 2,
            "image_item": {"media": media, "mid_size": cipher_len},
        }),
        2 => json!({
            "type": 5,
            "video_item": {"media": media, "video_size": cipher_len},
        }),
        4 => json!({
            "type": 3,
            "voice_item": {"media": media},
        }),
        _ => json!({
            "type": 4,
            "file_item": {
                "media": media,
                "file_name": name,
                "len": plaintext_len.to_string(),
            },
        }),
    }
}

pub fn upload_url(
    cdn_origin: &Url,
    full_url: Option<&str>,
    param: Option<&str>,
    filekey: &str,
) -> Option<Url> {
    if let Some(full) = full_url {
        return cdn_url(cdn_origin, full);
    }
    let param = param?;
    let base = cdn_origin.as_str().trim_end_matches('/');
    let mut url = Url::parse(&format!("{base}/upload")).ok()?;
    url.query_pairs_mut()
        .append_pair("encrypted_query_param", param)
        .append_pair("filekey", filekey);
    Some(url)
}

fn cdn_url(cdn_origin: &Url, full: &str) -> Option<Url> {
    let url = Url::parse(full).ok()?;
    (url.origin() == cdn_origin.origin() && url.username().is_empty() && url.password().is_none())
        .then_some(url)
}

#[test]
fn media_transfers_are_bound_to_the_configured_cdn() {
    let cdn = Url::parse("https://novac2c.cdn.weixin.qq.com/c2c").unwrap();
    let mut item = InboundMedia {
        name: "a".into(),
        url: None,
        query_param: Some("a&b".into()),
        key: None,
        plaintext_size: None,
        transcript: None,
    };
    let url = item.resolve_url(&cdn).unwrap();
    assert_eq!(url.path(), "/c2c/download");
    assert_eq!(url.query().unwrap(), "encrypted_query_param=a%26b");
    assert_eq!(
        upload_url(&cdn, None, Some("a&b"), "f")
            .unwrap()
            .query()
            .unwrap(),
        "encrypted_query_param=a%26b&filekey=f"
    );
    for url in [
        "http://127.0.0.1:7878/file",
        "https://example.com/file",
        "https://novac2c.cdn.weixin.qq.com:8443/",
        "https://user@novac2c.cdn.weixin.qq.com/",
        "https://:pass@novac2c.cdn.weixin.qq.com/",
    ] {
        item.url = Some(url.into());
        assert!(item.resolve_url(&cdn).is_none());
        assert!(upload_url(&cdn, Some(url), None, "f").is_none());
    }
    let fixture = Url::parse("http://127.0.0.1:1234/c2c").unwrap();
    assert!(cdn_url(&fixture, "http://127.0.0.1:1234/download").is_some());
    assert!(cdn_url(&fixture, "http://127.0.0.1:1235/download").is_none());
}

#[test]
fn media_round_trips_distinct_types_names_lengths_and_keys() {
    let key = [5; 16];
    for (name, ty, expected, fallback) in [
        ("note.JPG", 1, 2, "image-7.png"),
        ("short.mp4", 2, 5, "video-7.mp4"),
        ("voice.silk", 4, 3, "voice-7.silk"),
        ("doc.pdf", 3, 4, "doc.pdf"),
    ] {
        assert_eq!(media_type_for_name(name), ty);
        let item = media_item(ty, name, 12, 16, "query", &key);
        assert_eq!(item["type"], expected);
        let parsed = parse_item(&item, 7).unwrap();
        assert_eq!(parsed.name, fallback);
        assert_eq!(parsed.plaintext_size, (ty == 3).then_some(12));
        assert_eq!(decode_key(parsed.key.as_deref().unwrap()), Some(key));
    }
    let mut image = media_item(1, "i.png", 12, 16, "q", &key);
    image["image_item"]["aeskey"] = json!("preferred");
    assert_eq!(
        parse_item(&image, 1).unwrap().key.as_deref(),
        Some("preferred")
    );
    image["image_item"]["aeskey"] = json!("");
    assert_eq!(
        parse_item(&image, 1).unwrap().key.as_deref(),
        Some(encode_key(&key).as_str())
    );
    let voice = json!({"type":3,"voice_item":{"media":{"full_url":"x"}}});
    assert!(parse_item(&voice, 0).is_none());
    let plain = json!({"type":2,"image_item":{"media":{"full_url":"x"}}});
    assert!(parse_item(&plain, 0).unwrap().key.is_none());
}

#[test]
fn hex_keys_are_accepted_but_incomplete_blocks_are_rejected() {
    assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    assert!(strip_padding(vec![0; 16]).is_none());
    assert!(strip_padding(vec![17; 32]).is_none());
    assert!(strip_padding(vec![1, 2]).is_none());
    assert_eq!(strip_padding(vec![16; 16]), Some(Vec::new()));
    let key = rand::random::<[u8; 16]>();
    let encoded = hex::encode(key);
    assert_eq!(decode_key(&encoded), Some(key));
    let bytes = encrypt(b"note", &key);
    assert_eq!(decrypt(&bytes, &encoded).unwrap(), b"note");
    assert!(decrypt(&bytes[..15], &encoded).is_none());
    let mut partial = bytes;
    partial.push(1);
    assert!(decrypt(&partial, &encoded).is_none());
    assert!(decrypt(&[], &encoded).is_none());
}
