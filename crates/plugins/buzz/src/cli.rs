use crate::nostr::{normalize_pubkey, valid_hex};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

const MAX_OUTPUT: usize = 2 * 1024 * 1024;
const MAX_INPUT: usize = 128 * 1024;
const MAX_MESSAGE: usize = 900;

#[derive(Clone, Debug)]
pub struct CliOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug)]
pub enum CliError {
    Cancelled,
    Timeout,
    Unavailable,
    OutputTooLarge,
    Failed {
        code: Option<i32>,
        category: String,
        message: String,
    },
    InvalidReceipt,
    Rejected(String),
}

impl CliError {
    pub fn restricted(&self) -> bool {
        match self {
            Self::Failed {
                category, message, ..
            } => restricted_text(category) || restricted_text(message),
            Self::Rejected(message) => restricted_text(message),
            _ => false,
        }
    }

    pub fn rate_limited(&self) -> bool {
        match self {
            Self::Failed {
                category, message, ..
            } => {
                let text = format!("{category} {message}").to_ascii_lowercase();
                text.contains("rate") || text.contains("limit")
            }
            _ => false,
        }
    }
}

fn restricted_text(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    [
        "restricted",
        "not a channel member",
        "not channel member",
        "not a member",
        "forbidden",
        "unauthorized",
        "auth-required",
        "revoked",
    ]
    .iter()
    .any(|needle| value.contains(needle))
}

fn bounded(value: &str) -> String {
    let value = value.trim();
    if value.len() <= MAX_MESSAGE {
        value.to_owned()
    } else {
        let mut end = MAX_MESSAGE;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &value[..end])
    }
}

pub fn failure(output: &CliOutput, redact_path: Option<&Path>) -> CliError {
    let code = output.code;
    let text = output.stderr.trim();
    let mut category = String::new();
    let mut message = String::new();
    if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(text) {
        category = object
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        message = object
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
    }
    if message.is_empty() {
        message = text.to_owned();
    }
    if let Some(path) = redact_path {
        let full = path.to_string_lossy();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !full.is_empty() {
            message = message.replace(full.as_ref(), &name);
        }
    }
    if message.is_empty() {
        message = format!("buzz CLI failed with exit code {}", code.unwrap_or(1));
    }
    CliError::Failed {
        code,
        category: bounded(&category),
        message: bounded(&message),
    }
}

pub struct Cli {
    path: String,
    relay_url: String,
    private_key: String,
    auth_tag: Option<String>,
    timeout: Duration,
}

async fn read_output(pipe: impl tokio::io::AsyncRead + Unpin) -> Result<String, CliError> {
    let mut bytes = Vec::new();
    pipe.take((MAX_OUTPUT + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| CliError::InvalidReceipt)?;
    if bytes.len() > MAX_OUTPUT {
        return Err(CliError::OutputTooLarge);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn output_is_bounded_and_pre_cancelled_calls_do_not_spawn() {
    let bytes = vec![b'x'; MAX_OUTPUT + 1];
    assert!(matches!(
        read_output(&bytes[..]).await,
        Err(CliError::OutputTooLarge)
    ));
    assert_eq!(
        read_output(&bytes[..MAX_OUTPUT]).await.unwrap().len(),
        MAX_OUTPUT
    );
    let cli = Cli::new(
        String::new(),
        String::new(),
        String::new(),
        None,
        Duration::from_secs(1),
    );
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        cli.run(&[], None, &cancel).await,
        Err(CliError::Cancelled)
    ));
}

impl Cli {
    pub fn new(
        path: String,
        relay_url: String,
        private_key: String,
        auth_tag: Option<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            path,
            relay_url,
            private_key,
            auth_tag,
            timeout,
        }
    }

    pub async fn run(
        &self,
        args: &[&str],
        input: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<CliOutput, CliError> {
        if cancel.is_cancelled() {
            return Err(CliError::Cancelled);
        }
        if input.is_some_and(|input| input.len() > MAX_INPUT) {
            return Err(CliError::OutputTooLarge);
        }
        let mut command = Command::new(&self.path);
        command
            .args(args)
            .env_clear()
            .env("BUZZ_RELAY_URL", &self.relay_url)
            .env("BUZZ_PRIVATE_KEY", &self.private_key)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(tag) = &self.auth_tag {
            command.env("BUZZ_AUTH_TAG", tag);
        }
        for key in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SystemRoot",
            "PATHEXT",
            "TEMP",
            "TMP",
            "TMPDIR",
            "LOCALAPPDATA",
            "APPDATA",
            "XDG_CONFIG_HOME",
        ] {
            if let Ok(value) = std::env::var(key) {
                command.env(key, value);
            }
        }
        let mut child = command.spawn().map_err(|_| CliError::Unavailable)?;
        // Once spawned, losing any pipe or the exit status leaves acceptance unknown.
        // Keep the child in this future so dropping the request also kills the CLI.
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or(CliError::InvalidReceipt)?;
        let stderr = child.stderr.take().ok_or(CliError::InvalidReceipt)?;
        let exchange = async move {
            let write = async {
                if let (Some(mut pipe), Some(input)) = (stdin, input) {
                    pipe.write_all(input.as_bytes())
                        .await
                        .map_err(|_| CliError::InvalidReceipt)?;
                }
                Ok(())
            };
            let (_, stdout, stderr, status) =
                tokio::try_join!(write, read_output(stdout), read_output(stderr), async {
                    child.wait().await.map_err(|_| CliError::InvalidReceipt)
                })?;
            Ok(CliOutput {
                code: status.code(),
                stdout,
                stderr,
            })
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(CliError::Cancelled),
            result = tokio::time::timeout(self.timeout, exchange) => result.unwrap_or(Err(CliError::Timeout)),
        }
    }

    async fn json(&self, args: &[&str], cancel: &CancellationToken) -> Result<Value, CliError> {
        let output = self.run(args, None, cancel).await?;
        if output.code != Some(0) {
            return Err(failure(&output, None));
        }
        serde_json::from_str(&output.stdout).map_err(|_| CliError::InvalidReceipt)
    }

    pub async fn users_get(
        &self,
        pubkey: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Profile>, CliError> {
        let mut args = vec!["users", "get"];
        if let Some(pubkey) = pubkey {
            args.extend(["--pubkey", pubkey]);
        }
        let value = self.json(&args, cancel).await?;
        let rows = value.as_array().ok_or(CliError::InvalidReceipt)?;
        let mut profiles = Vec::new();
        for row in rows {
            let Some(pubkey) = row.get("pubkey").and_then(Value::as_str) else {
                continue;
            };
            let pubkey = normalize_pubkey(pubkey).map_err(|_| CliError::InvalidReceipt)?;
            profiles.push(Profile {
                pubkey,
                display_name: row
                    .get("display_name")
                    .and_then(Value::as_str)
                    .or_else(|| row.get("name").and_then(Value::as_str))
                    .unwrap_or_default()
                    .trim()
                    .to_owned(),
            });
        }
        Ok(profiles)
    }

    pub async fn channels_list(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Vec<Channel>, CliError> {
        let value = self.json(&["channels", "list"], cancel).await?;
        let rows = value.as_array().ok_or(CliError::InvalidReceipt)?;
        let mut channels = Vec::new();
        for row in rows {
            let Some(channel_id) = row.get("channel_id").and_then(Value::as_str) else {
                continue;
            };
            if !valid_id(channel_id) {
                continue;
            }
            channels.push(Channel {
                channel_id: channel_id.to_owned(),
                name: row
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                description: row
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                archived: row
                    .get("archived")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
        }
        Ok(channels)
    }

    pub async fn dms_list(&self, cancel: &CancellationToken) -> Result<Vec<Dm>, CliError> {
        let value = self.json(&["dms", "list"], cancel).await?;
        let rows = value.as_array().ok_or(CliError::InvalidReceipt)?;
        let mut dms = Vec::new();
        for row in rows {
            let Some(dm_id) = row
                .get("dm_id")
                .or_else(|| row.get("channel_id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            if valid_id(dm_id) {
                dms.push(Dm {
                    dm_id: dm_id.to_owned(),
                });
            }
        }
        Ok(dms)
    }

    pub async fn channels_members(
        &self,
        channel: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<Member>, CliError> {
        let value = self
            .json(&["channels", "members", "--channel", channel], cancel)
            .await?;
        let rows = value.as_array().ok_or(CliError::InvalidReceipt)?;
        let mut members = Vec::new();
        for row in rows {
            let Some(pubkey) = row
                .get("pubkey")
                .and_then(Value::as_str)
                .or_else(|| row.as_str())
            else {
                continue;
            };
            let Ok(pubkey) = normalize_pubkey(pubkey) else {
                continue;
            };
            members.push(Member {
                pubkey,
                role: row
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            });
        }
        Ok(members)
    }

    pub async fn messages_get(
        &self,
        channel: &str,
        limit: usize,
        since: Option<i64>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Value>, CliError> {
        let limit = limit.to_string();
        let since = since.map(|since| since.to_string());
        let mut args = vec!["messages", "get", "--channel", channel, "--limit", &limit];
        if let Some(since) = since.as_deref() {
            args.extend(["--since", since]);
        }
        let value = self.json(&args, cancel).await?;
        let rows = value.as_array().ok_or(CliError::InvalidReceipt)?;
        Ok(rows.iter().filter(|row| row.is_object()).cloned().collect())
    }

    pub async fn send(
        &self,
        channel: &str,
        content: &str,
        reply_to: Option<&str>,
        file: Option<&Path>,
        cancel: &CancellationToken,
    ) -> Result<String, CliError> {
        let mut args = vec!["messages", "send", "--channel", channel];
        if let Some(file) = file {
            let path = file.to_str().ok_or(CliError::InvalidReceipt)?;
            args.extend(["--file", path]);
        }
        args.extend(["--content", "-"]);
        if let Some(reply_to) = reply_to {
            args.extend(["--reply-to", reply_to]);
        }
        let output = self.run(&args, Some(content), cancel).await?;
        let redact = file;
        if output.code != Some(0) {
            return Err(failure(&output, redact));
        }
        let value: Value =
            serde_json::from_str(&output.stdout).map_err(|_| CliError::InvalidReceipt)?;
        if value.get("accepted").and_then(Value::as_bool) == Some(false) {
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("message was not accepted");
            return Err(CliError::Rejected(bounded(message)));
        }
        let event_id = value
            .get("event_id")
            .and_then(Value::as_str)
            .filter(|event_id| valid_hex(event_id, 64))
            .ok_or(CliError::InvalidReceipt)?;
        Ok(event_id.to_ascii_lowercase())
    }
}

pub fn valid_id(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 512
        && !value.chars().any(char::is_control)
        && !value.starts_with('-')
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Profile {
    pub pubkey: String,
    pub display_name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Channel {
    pub channel_id: String,
    pub name: String,
    pub description: String,
    pub archived: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Dm {
    pub dm_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Member {
    pub pubkey: String,
    pub role: String,
}
