//! Async client for the typed gateway subset. RPC uses the caller's authenticated transport.
use anyhow::{Result, ensure};
use mercury_protocol::{CAPABILITIES, Capabilities, Health};
use reqwest::{Client, Url, redirect::Policy};
use serde_json::{Value, json};
use std::time::Duration;

pub trait RpcTransport {
    type Error;
    fn request(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, Self::Error>> + Send;
}

pub async fn capabilities<T: RpcTransport>(client: &T) -> Result<Capabilities>
where
    T::Error: std::error::Error + Send + Sync + 'static,
{
    Ok(serde_json::from_value(
        client.request(CAPABILITIES, json!({})).await?,
    )?)
}

pub struct Gateway {
    http: Client,
    health: Url,
}

impl Gateway {
    pub fn new(origin: &str) -> Result<Self> {
        let url = Url::parse(origin)?;
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "Expected a gateway origin without credentials or path"
        );
        let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
        ensure!(
            url.scheme() == "https" || (local && url.scheme() == "http"),
            "Remote gateways require HTTPS"
        );
        let http = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            http,
            health: url.join("/health")?,
        })
    }

    pub async fn health(&self, token: Option<&str>) -> Result<Health> {
        let mut request = self.http.get(self.health.clone());
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let mut response = request.send().await?;
        ensure!(
            matches!(response.status().as_u16(), 200 | 503),
            "Unexpected health status {}",
            response.status()
        );
        let mut body = vec![];
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                body.len() + chunk.len() <= 65536,
                "Oversized health response"
            );
            body.extend_from_slice(&chunk);
        }
        Ok(serde_json::from_slice(&body)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_remote_cleartext_and_credential_urls() {
        for url in [
            "http://example.org",
            "https://example.org/x",
            "https://name@example.org",
            "https://example.org/?key=x",
        ] {
            assert!(Gateway::new(url).is_err());
        }
    }

    struct Mock;
    impl RpcTransport for Mock {
        type Error = std::io::Error;
        async fn request(&self, method: &str, params: Value) -> Result<Value, Self::Error> {
            assert_eq!(method, CAPABILITIES);
            assert_eq!(params, json!({}));
            Ok(
                json!({"per_session_exclusive_submit":true,"client_mcp":false,"hosted_room_execution":false,"future_flag":1}),
            )
        }
    }
    #[tokio::test]
    async fn parses_additive_capability_responses() {
        assert!(
            capabilities(&Mock)
                .await
                .unwrap()
                .per_session_exclusive_submit
        );
    }
}
