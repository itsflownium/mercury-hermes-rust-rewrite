use crate::Origin;
use crate::nostr::{Event, hex_decode, valid_hex};
use mercury_gateway_core::messaging::{
    AttachmentManifest, AttachmentRef, Ingress, MediaPurpose, MediaSource,
};
use reqwest::{Client, Url, header};
use ring::digest::{SHA256, digest};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const MAX_ATTACHMENTS: usize = 4;
const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 20 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
const MEDIA_GRANT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug)]
pub(crate) struct Imeta {
    pub url: String,
    pub sha256: [u8; 32],
    pub size: usize,
    pub filename: String,
}

fn safe_filename(value: &str) -> String {
    let name = value.replace('\\', "/");
    let name = name.rsplit('/').next().unwrap_or_default();
    let name: String = name
        .chars()
        .filter(|character| !character.is_control() && *character != '\u{7f}')
        .collect();
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." {
        return "attachment.bin".into();
    }
    if name.len() <= 120 {
        return name.to_owned();
    }
    let suffix = name
        .rfind('.')
        .map(|index| &name[index..])
        .filter(|suffix| suffix.len() <= 20)
        .unwrap_or_default();
    let stem = &name[..name.len() - suffix.len()];
    let mut end = 120usize.saturating_sub(suffix.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", stem[..end].trim_end_matches([' ', '.']), suffix)
}

pub(crate) fn parse_imeta(
    event: &Event,
    allowed: &BTreeSet<Origin>,
    loopback_fixture: bool,
) -> (Vec<Imeta>, usize) {
    let mut attachments = Vec::new();
    let mut rejected = 0usize;
    let mut total = 0usize;
    for tag in event.tags_named("imeta") {
        if attachments.len() >= MAX_ATTACHMENTS {
            rejected += 1;
            continue;
        }
        let mut fields = std::collections::BTreeMap::<&str, &str>::new();
        for field in &tag[1..] {
            if let Some((key, value)) = field.split_once(' ')
                && !fields.contains_key(key)
            {
                fields.insert(key, value.trim());
            }
        }
        let url_text = fields.get("url").copied().unwrap_or_default();
        let digest_text = fields
            .get("x")
            .copied()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let size_text = fields.get("size").copied().unwrap_or_default();
        let Ok(url) = Url::parse(url_text) else {
            rejected += 1;
            continue;
        };
        let Some(origin) = Origin::new(&url) else {
            rejected += 1;
            continue;
        };
        let allowed_scheme = origin.scheme == "https"
            || (loopback_fixture && origin.scheme == "http" && origin.loopback());
        let Ok(size) = size_text.parse::<usize>() else {
            rejected += 1;
            continue;
        };
        let Some(sha_bytes) = hex_decode(&digest_text, 32).filter(|_| valid_hex(&digest_text, 64))
        else {
            rejected += 1;
            continue;
        };

        if !allowed_scheme
            || !allowed.contains(&origin)
            || url.username() != ""
            || url.password().is_some()
            || url.fragment().is_some()
            || url.path().is_empty()
            || size == 0
            || size > MAX_ATTACHMENT_BYTES
            || total.saturating_add(size) > MAX_TOTAL_BYTES
        {
            rejected += 1;
            continue;
        }
        total += size;
        let sha256: [u8; 32] = sha_bytes.try_into().expect("32-byte digest");
        attachments.push(Imeta {
            url: url.to_string(),
            sha256,
            size,
            filename: safe_filename(fields.get("filename").copied().unwrap_or_default()),
        });
    }
    (attachments, rejected)
}

async fn fetch(meta: &Imeta, cancel: &CancellationToken) -> Result<Vec<u8>, ()> {
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|_| ())?;
    let request = client
        .get(&meta.url)
        .header(header::ACCEPT_ENCODING, "identity");
    let response = tokio::select! {
        _ = cancel.cancelled() => return Err(()),
        response = request.send() => response.map_err(|_| ())?,
    };
    if response.status() != reqwest::StatusCode::OK {
        return Err(());
    }
    if response
        .content_length()
        .is_some_and(|length| length != meta.size as u64)
    {
        return Err(());
    }
    let mut bytes = Vec::with_capacity(meta.size);
    let mut response = response;
    loop {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => return Err(()),
            chunk = response.chunk() => chunk.map_err(|_| ())?,
        };
        let Some(chunk) = chunk else {
            break;
        };
        if chunk.len() > meta.size - bytes.len() {
            return Err(());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() != meta.size {
        return Err(());
    }
    let hash = digest(&SHA256, &bytes);
    if hash.as_ref() != meta.sha256 {
        return Err(());
    }
    Ok(bytes)
}

pub(crate) async fn stage_attachments(
    ingress: &Ingress,
    source: MediaSource,
    attachments: Vec<Imeta>,
    cancel: &CancellationToken,
) -> Vec<AttachmentRef> {
    let mut staged = Vec::new();
    for meta in attachments {
        let manifest = AttachmentManifest {
            name: meta.filename.clone(),
            size: Some(meta.size),
            sha256: Some(meta.sha256),
        };
        let grant = match ingress
            .authorize_adapter_media(
                source.clone(),
                manifest,
                MediaPurpose::Attachment,
                MEDIA_GRANT,
                MAX_ATTACHMENT_BYTES,
            )
            .await
        {
            Ok(grant) => grant,
            Err(mercury_gateway_core::messaging::GatewayError::Forbidden)
            | Err(mercury_gateway_core::messaging::GatewayError::Unsupported) => break,
            Err(_) => continue,
        };
        let Ok(bytes) = fetch(&meta, cancel).await else {
            continue;
        };
        let open_bytes = &bytes[..];
        if let Ok(reference) = ingress
            .stage_attachment(grant, || async { Ok(open_bytes) })
            .await
        {
            staged.push(reference);
        }
    }
    staged
}
