use crate::{Auth, Security, Settings, error::MailError, tls::ClientTls, wire::Wire};
use base64::Engine;
use std::{collections::BTreeSet, time::Duration};
use tokio_util::sync::CancellationToken;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const IO_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) enum SendOutcome {
    Accepted,
    Temporary { after: Duration, reason: String },
    Rejected { reason: String },
    Uncertain,
}

#[derive(Default)]
struct Capabilities {
    starttls: bool,
    auth: BTreeSet<String>,
    smtp_utf8: bool,
}

struct SmtpClient {
    wire: Wire,
    cancel: CancellationToken,
    capabilities: Capabilities,
}

async fn timed<T>(
    cancel: &CancellationToken,
    duration: Duration,
    future: impl std::future::Future<Output = anyhow::Result<T>>,
) -> Result<T, MailError> {
    if cancel.is_cancelled() {
        return Err(MailError::Cancelled);
    }
    tokio::select! {
        _ = cancel.cancelled() => Err(MailError::Cancelled),
        result = tokio::time::timeout(duration, future) => match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => Err(MailError::Network),
            Err(_) => Err(MailError::Network),
        }
    }
}

impl SmtpClient {
    async fn connect(
        settings: &Settings,
        credential: &str,
        tls: &ClientTls,
        cancel: &CancellationToken,
    ) -> Result<Self, MailError> {
        let host = settings.smtp_host.clone();
        let port = settings.smtp_port;
        let security = settings.smtp_security;
        let tls = tls.clone();
        let wire = timed(cancel, CONNECT_TIMEOUT, async move {
            if security == Security::Tls {
                Wire::connect_tls(&host, port, tls).await
            } else {
                Wire::connect_plain(&host, port, tls).await
            }
        })
        .await?;
        let mut client = Self {
            wire,
            cancel: cancel.clone(),
            capabilities: Capabilities::default(),
        };
        let (code, _) = client.read_response().await?;
        if code == 421 || (400..500).contains(&code) {
            return Err(MailError::ServerTemp);
        }
        if code != 220 {
            return Err(MailError::Protocol);
        }
        client.ehlo().await?;
        if settings.smtp_security == Security::StartTls {
            if !client.capabilities.starttls {
                return Err(MailError::Protocol);
            }
            let (code, _) = client.command("STARTTLS").await?;
            if code != 220 {
                return Err(MailError::Protocol);
            }
            let cancel = client.cancel.clone();
            timed(&cancel, CONNECT_TIMEOUT, async {
                client.wire.upgrade_tls().await
            })
            .await
            .map_err(|error| match error {
                MailError::Network => MailError::Tls,
                other => other,
            })?;
            client.ehlo().await?;
        }
        client.authenticate_with(settings, credential).await?;
        Ok(client)
    }

    async fn command(&mut self, line: &str) -> Result<(u16, Vec<String>), MailError> {
        let cancel = self.cancel.clone();
        timed(&cancel, IO_TIMEOUT, async {
            self.wire
                .write_all(format!("{line}\r\n").as_bytes())
                .await?;
            self.wire.flush().await?;
            self.read_response_inner().await
        })
        .await
    }

    async fn read_response(&mut self) -> Result<(u16, Vec<String>), MailError> {
        let cancel = self.cancel.clone();
        timed(&cancel, IO_TIMEOUT, async {
            self.read_response_inner().await
        })
        .await
    }

    async fn read_response_inner(&mut self) -> anyhow::Result<(u16, Vec<String>)> {
        let mut lines = Vec::new();
        loop {
            let line = self.wire.read_line().await?;
            if line.len() < 3 {
                anyhow::bail!("Invalid SMTP response");
            }
            let code = line[..3].parse::<u16>()?;
            let rest = line.get(4..).unwrap_or_default().to_owned();
            lines.push(rest);
            if line.as_bytes().get(3) != Some(&b'-') {
                return Ok((code, lines));
            }
        }
    }

    async fn ehlo(&mut self) -> Result<(), MailError> {
        let (code, lines) = self.command("EHLO mercury.local").await?;
        if code != 250 {
            return Err(MailError::Protocol);
        }
        let mut capabilities = Capabilities::default();
        for line in lines.iter().skip(1) {
            let upper = line.trim().to_ascii_uppercase();
            if upper.starts_with("STARTTLS") {
                capabilities.starttls = true;
            }
            if upper.starts_with("SMTPUTF8") {
                capabilities.smtp_utf8 = true;
            }
            if let Some(rest) = upper.strip_prefix("AUTH ") {
                for mechanism in rest.split_whitespace() {
                    capabilities.auth.insert(mechanism.to_owned());
                }
            }
        }
        self.capabilities = capabilities;
        Ok(())
    }

    async fn authenticate_with(
        &mut self,
        settings: &Settings,
        credential: &str,
    ) -> Result<(), MailError> {
        let username = settings.username();
        match settings.auth {
            Auth::Password => {
                let prefer_login = self.capabilities.auth.contains("LOGIN")
                    && !self.capabilities.auth.contains("PLAIN")
                    && !self.capabilities.auth.is_empty();
                if prefer_login {
                    self.auth_login(username, credential).await
                } else {
                    let payload = format!("\0{username}\0{credential}");
                    let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
                    let (code, _) = self.command(&format!("AUTH PLAIN {encoded}")).await?;
                    match code {
                        235 => Ok(()),
                        504 if self.capabilities.auth.contains("LOGIN") => {
                            self.auth_login(username, credential).await
                        }
                        400..=499 => Err(MailError::ServerTemp),
                        _ => Err(MailError::Auth),
                    }
                }
            }
            Auth::XOAuth2 => {
                let payload = format!("user={username}\x01auth=Bearer {credential}\x01\x01");
                let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
                let (mut code, _) = self.command(&format!("AUTH XOAUTH2 {encoded}")).await?;
                if code == 334 {
                    let cancel = self.cancel.clone();
                    timed(&cancel, IO_TIMEOUT, async {
                        self.wire.write_all(b"\r\n").await?;
                        self.wire.flush().await?;
                        self.read_response_inner().await
                    })
                    .await
                    .map(|(next, _)| code = next)?;
                }
                match code {
                    235 => Ok(()),
                    400..=499 => Err(MailError::ServerTemp),
                    _ => Err(MailError::Auth),
                }
            }
        }
    }

    async fn auth_login(&mut self, username: &str, credential: &str) -> Result<(), MailError> {
        let (code, _) = self.command("AUTH LOGIN").await?;
        if code != 334 {
            return Err(MailError::Auth);
        }
        let user = base64::engine::general_purpose::STANDARD.encode(username);
        let (code, _) = self.command(&user).await?;
        if code != 334 {
            return Err(MailError::Auth);
        }
        let pass = base64::engine::general_purpose::STANDARD.encode(credential);
        let (code, _) = self.command(&pass).await?;
        match code {
            235 => Ok(()),
            400..=499 => Err(MailError::ServerTemp),
            _ => Err(MailError::Auth),
        }
    }

    async fn quit(mut self) {
        let _ = self.command("QUIT").await;
        self.wire.close().await;
    }
}

fn dot_stuff(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 64 + 8);
    let mut line_start = true;
    for &byte in raw {
        if line_start && byte == b'.' {
            out.push(b'.');
        }
        out.push(byte);
        line_start = byte == b'\n';
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

fn envelope_address(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > 254
        || value.chars().any(|ch| {
            ch.is_control() || ch.is_whitespace() || matches!(ch, '<' | '>' | '\r' | '\n')
        })
    {
        return None;
    }
    Some(value.to_owned())
}

pub(crate) async fn verify(
    settings: &Settings,
    credential: &str,
    tls: &ClientTls,
    cancel: &CancellationToken,
) -> Result<(), MailError> {
    let client = SmtpClient::connect(settings, credential, tls, cancel).await?;
    client.quit().await;
    Ok(())
}

pub(crate) async fn send_message(
    settings: &Settings,
    credential: &str,
    tls: &ClientTls,
    cancel: &CancellationToken,
    from: &str,
    to: &str,
    raw: &[u8],
) -> Result<SendOutcome, MailError> {
    let Some(from) = envelope_address(from) else {
        return Ok(SendOutcome::Rejected {
            reason: "invalid_sender".into(),
        });
    };
    let Some(to) = envelope_address(to) else {
        return Ok(SendOutcome::Rejected {
            reason: "invalid_recipient".into(),
        });
    };
    let mut client = SmtpClient::connect(settings, credential, tls, cancel).await?;
    let needs_utf8 = !from.is_ascii() || !to.is_ascii();
    if needs_utf8 && !client.capabilities.smtp_utf8 {
        client.quit().await;
        return Ok(SendOutcome::Rejected {
            reason: "smtputf8_unavailable".into(),
        });
    }
    let mail = if needs_utf8 {
        format!("MAIL FROM:<{from}> SMTPUTF8")
    } else {
        format!("MAIL FROM:<{from}>")
    };
    let (code, lines) = client.command(&mail).await?;
    if !(200..300).contains(&code) {
        client.quit().await;
        return Ok(classify_envelope(code, &lines));
    }
    let (code, lines) = client.command(&format!("RCPT TO:<{to}>")).await?;
    if !(200..300).contains(&code) {
        client.quit().await;
        return Ok(classify_envelope(code, &lines));
    }
    let (code, lines) = client.command("DATA").await?;
    if code != 354 {
        client.quit().await;
        return Ok(classify_envelope(code, &lines));
    }
    let payload = dot_stuff(raw);
    let cancel_token = client.cancel.clone();
    let write_result = timed(&cancel_token, IO_TIMEOUT, async {
        client.wire.write_all(&payload).await?;
        client.wire.flush().await
    })
    .await;
    if let Err(error) = write_result {
        client.wire.close().await;
        return Err(error);
    }
    let cancel_token = client.cancel.clone();
    let response = tokio::select! {
        _ = cancel_token.cancelled() => {
            client.wire.close().await;
            return Ok(SendOutcome::Uncertain);
        }
        result = tokio::time::timeout(IO_TIMEOUT, async { client.read_response_inner().await }) => result,
    };
    let outcome = match response {
        Ok(Ok((code, lines))) => {
            if (200..300).contains(&code) {
                SendOutcome::Accepted
            } else {
                classify_envelope(code, &lines)
            }
        }
        Ok(Err(_)) | Err(_) => SendOutcome::Uncertain,
    };
    if !matches!(outcome, SendOutcome::Uncertain) {
        client.quit().await;
    } else {
        client.wire.close().await;
    }
    Ok(outcome)
}

fn classify_envelope(code: u16, lines: &[String]) -> SendOutcome {
    let reason = lines
        .last()
        .cloned()
        .unwrap_or_default()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(160)
        .collect::<String>();
    if (400..500).contains(&code) {
        SendOutcome::Temporary {
            after: Duration::from_secs(30),
            reason: if reason.is_empty() {
                format!("smtp_{code}")
            } else {
                reason
            },
        }
    } else {
        SendOutcome::Rejected {
            reason: if reason.is_empty() {
                format!("smtp_{code}")
            } else {
                reason
            },
        }
    }
}
