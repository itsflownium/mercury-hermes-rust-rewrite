use super::ApiError;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_2048_8192_SHA256, RSA_PKCS1_SHA256, RsaKeyPair, RsaPublicKeyComponents},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

const MAX_TOKEN: usize = 16_384;
const KEY_TTL: Duration = Duration::from_secs(3_600);
const KEY_RETRY: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(super) enum VerifyError {
    Invalid,
    Unavailable,
}

#[derive(Deserialize)]
struct TokenHeader {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct TokenClaims {
    iss: String,
    aud: Value,
    exp: u64,
    iat: u64,
    nbf: Option<u64>,
}

#[derive(Deserialize)]
struct Key {
    kid: String,
    kty: String,
    alg: Option<String>,
    #[serde(rename = "use")]
    purpose: Option<String>,
    n: String,
    e: String,
}

#[derive(Deserialize)]
struct Keys {
    keys: Vec<Key>,
}

pub(super) struct Verifier {
    client: reqwest::Client,
    jwks_url: String,
    issuer: String,
    audience: String,
    keys: Mutex<Option<(Instant, Keys)>>,
}

impl Verifier {
    pub(super) fn new(
        client: reqwest::Client,
        jwks_url: String,
        issuer: String,
        audience: String,
    ) -> Self {
        Self {
            client,
            jwks_url,
            issuer,
            audience,
            keys: Mutex::new(None),
        }
    }

    pub(super) async fn verify(&self, compact: &str) -> Result<(), VerifyError> {
        if compact.len() > MAX_TOKEN {
            return Err(VerifyError::Invalid);
        }
        let (signed, signature) = compact.rsplit_once('.').ok_or(VerifyError::Invalid)?;
        let (header, claims) = signed.split_once('.').ok_or(VerifyError::Invalid)?;
        let header: TokenHeader = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(header)
                .map_err(|_| VerifyError::Invalid)?,
        )
        .map_err(|_| VerifyError::Invalid)?;
        if header.alg != "RS256" || header.kid.is_empty() {
            return Err(VerifyError::Invalid);
        }
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .map_err(|_| VerifyError::Invalid)?;
        let key = self.key(&header.kid).await?;
        let key = RsaPublicKeyComponents {
            n: URL_SAFE_NO_PAD
                .decode(&key.n)
                .map_err(|_| VerifyError::Invalid)?,
            e: URL_SAFE_NO_PAD
                .decode(&key.e)
                .map_err(|_| VerifyError::Invalid)?,
        };
        key.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
            .map_err(|_| VerifyError::Invalid)?;
        let claims: TokenClaims = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(claims)
                .map_err(|_| VerifyError::Invalid)?,
        )
        .map_err(|_| VerifyError::Invalid)?;
        let now = unix_seconds();
        let audience = claims.aud.as_str() == Some(self.audience.as_str())
            || claims.aud.as_array().is_some_and(|values| {
                values
                    .iter()
                    .any(|value| value.as_str() == Some(self.audience.as_str()))
            });
        if claims.iss != self.issuer
            || !audience
            || claims.exp <= now
            || claims.iat > now + 60
            || claims.iat >= claims.exp
            || claims.nbf.is_some_and(|nbf| nbf > now + 60)
        {
            return Err(VerifyError::Invalid);
        }
        Ok(())
    }

    async fn key(&self, kid: &str) -> Result<Key, VerifyError> {
        let refresh = {
            let cache = self
                .keys
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.as_ref().is_none_or(|(loaded, keys)| {
                loaded.elapsed() >= KEY_TTL
                    || (loaded.elapsed() >= KEY_RETRY
                        && !keys.keys.iter().any(|key| key.kid == kid))
            })
        };
        if refresh {
            let response = self
                .client
                .get(&self.jwks_url)
                .send()
                .await
                .map_err(|_| VerifyError::Unavailable)?;
            if !response.status().is_success() {
                return Err(VerifyError::Unavailable);
            }
            let keys: Keys = response
                .json()
                .await
                .map_err(|_| VerifyError::Unavailable)?;
            let mut cache = self
                .keys
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *cache = Some((Instant::now(), keys));
        }
        let cache = self
            .keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let keys = &cache.as_ref().ok_or(VerifyError::Unavailable)?.1;
        let mut matches = keys.keys.iter().filter(|key| key.kid == kid);
        let key = matches.next().ok_or(VerifyError::Invalid)?;
        if matches.next().is_some()
            || key.kty != "RSA"
            || key.alg.as_deref().is_some_and(|alg| alg != "RS256")
            || key
                .purpose
                .as_deref()
                .is_some_and(|purpose| purpose != "sig")
        {
            return Err(VerifyError::Invalid);
        }
        Ok(Key {
            kid: key.kid.clone(),
            kty: key.kty.clone(),
            alg: key.alg.clone(),
            purpose: key.purpose.clone(),
            n: key.n.clone(),
            e: key.e.clone(),
        })
    }
}

pub(super) struct ServiceAccount {
    client: reqwest::Client,
    token_url: String,
    email: String,
    key: RsaKeyPair,
    cache: Mutex<Option<(String, Instant)>>,
}

impl ServiceAccount {
    pub(super) fn new(
        client: reqwest::Client,
        token_url: String,
        email: String,
        key_pem: &str,
    ) -> anyhow::Result<Self> {
        let der = parse_pkcs8_pem(key_pem)?;
        let key = RsaKeyPair::from_pkcs8(&der)
            .map_err(|_| anyhow::anyhow!("Invalid Google service account private key"))?;
        Ok(Self {
            client,
            token_url,
            email,
            key,
            cache: Mutex::new(None),
        })
    }

    pub(super) async fn token(&self, cancel: &CancellationToken) -> Result<String, ApiError> {
        {
            let cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((token, expires_at)) = cache.as_ref()
                && Instant::now() + Duration::from_secs(60) < *expires_at
            {
                return Ok(token.clone());
            }
        }
        let assertion = self.assertion()?;
        let form = form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
            .append_pair("assertion", &assertion)
            .finish();
        let request = self
            .client
            .post(&self.token_url)
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form);
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            response = request.send() => response.map_err(|_| ApiError::Network)?,
        };
        let status = response.status();
        let retry_after = retry_after(&response);
        let text = tokio::select! {
            _ = cancel.cancelled() => return Err(ApiError::Cancelled),
            text = response.text() => text.map_err(|_| ApiError::Network)?,
        };
        if !status.is_success() {
            return Err(http_failure(status, retry_after));
        }
        let value: Value = serde_json::from_str(&text).map_err(|_| ApiError::Uncertain)?;
        let token = value["access_token"]
            .as_str()
            .filter(|token| !token.is_empty())
            .ok_or(ApiError::Uncertain)?
            .to_owned();
        let expires_in = value["expires_in"]
            .as_u64()
            .or_else(|| {
                value["expires_in"]
                    .as_str()
                    .and_then(|value| value.parse().ok())
            })
            .unwrap_or(3_600);
        let expires_at = Instant::now() + Duration::from_secs(expires_in);
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *cache = Some((token.clone(), expires_at));
        Ok(token)
    }

    fn assertion(&self) -> Result<String, ApiError> {
        let now = unix_seconds();
        let header = URL_SAFE_NO_PAD.encode(json!({"alg":"RS256","typ":"JWT"}).to_string());
        let claims = URL_SAFE_NO_PAD.encode(
            json!({
                "iss": self.email,
                "scope": "https://www.googleapis.com/auth/chat.bot",
                "aud": self.token_url,
                "iat": now,
                "exp": now + 3_600,
            })
            .to_string(),
        );
        let signed = format!("{header}.{claims}");
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signed.as_bytes(),
                &mut signature,
            )
            .map_err(|_| ApiError::Configuration)?;
        Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

fn parse_pkcs8_pem(pem: &str) -> anyhow::Result<Vec<u8>> {
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("-----"))
        .collect::<Vec<_>>()
        .join("");
    anyhow::ensure!(
        !body.is_empty(),
        "Google service account private key is required"
    );
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|_| anyhow::anyhow!("Invalid Google service account private key"))
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

fn http_failure(status: reqwest::StatusCode, retry_after: Option<Duration>) -> ApiError {
    match status {
        reqwest::StatusCode::TOO_MANY_REQUESTS => ApiError::RateLimited {
            retry_after: retry_after.unwrap_or(Duration::from_secs(1)),
        },
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => ApiError::Credentials,
        status if status.is_server_error() => ApiError::Retryable,
        status => ApiError::Rejected {
            code: i64::from(status.as_u16()),
            message: status.to_string(),
        },
    }
}
