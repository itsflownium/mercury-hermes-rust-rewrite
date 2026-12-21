//! Manage the selected profile’s independent gateway owner.
use crate::i18n::tr;
use iced::Task;
use mercury_engine::Config;
use mercury_gateway::{
    client::{ClientOptions, GatewayClient},
    owner::{OwnerConnection, ensure_local},
};
use serde_json::{Value, json};
use std::{fmt, path::PathBuf, time::Duration};

#[derive(Clone)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Discover,
    CopyAddress,
    CopyToken,
    EnrollOwner,
    Enrolled(Result<(), String>),
    Started(u64, Result<Info, String>),
    Stopped(u64, bool, Result<(), String>),
    Discovered(u64, Result<Value, String>),
    Token(Result<String, String>),
}
impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Restart => "Restart",
            Self::Discover => "Discover",
            Self::CopyAddress => "CopyAddress",
            Self::CopyToken => "CopyToken",
            Self::EnrollOwner => "EnrollOwner",
            Self::Enrolled(_) => "Enrolled",
            Self::Started(..) => "Started",
            Self::Stopped(..) => "Stopped",
            Self::Discovered(..) => "Discovered",
            Self::Token(_) => "Token([redacted])",
        })
    }
}
#[derive(Clone, Debug)]
pub struct Info {
    pub http_url: String,
    pub websocket_url: String,
    pub profile_root: PathBuf,
    owner: OwnerConnection,
}
pub struct State {
    generation: u64,
    info: Option<Info>,
    details: Option<Value>,
    error: Option<String>,
    notice: Option<String>,
    busy: bool,
    stopping: bool,
}
/// A borrowed snapshot for the gateway controls. Keep the owner handle private.
pub(super) struct Status<'a> {
    pub info: Option<&'a Info>,
    pub details: Option<&'a Value>,
    pub error: Option<&'a str>,
    pub notice: Option<&'a str>,
    pub busy: bool,
    pub stopping: bool,
    pub managed: bool,
}

impl State {
    pub(super) fn status(&self) -> Status<'_> {
        Status {
            info: self.info.as_ref(),
            details: self.details.as_ref(),
            error: self.error.as_deref(),
            notice: self.notice.as_deref(),
            busy: self.busy,
            stopping: self.stopping,
            managed: self.info.as_ref().is_some_and(|i| i.owner.is_native()),
        }
    }

    /// The running gateway's HTTP base URL, if it is up.
    pub fn http_url(&self) -> Option<&str> {
        self.info.as_ref().map(|i| i.http_url.as_str())
    }
}
impl Default for State {
    fn default() -> Self {
        Self {
            generation: 0,
            info: None,
            details: None,
            error: None,
            notice: None,
            busy: false,
            stopping: false,
        }
    }
}
impl State {
    pub fn update(
        &mut self,
        action: Action,
        profile_root: Option<PathBuf>,
        provider: Config,
    ) -> Task<Action> {
        match action {
            Action::Start if !self.busy && self.info.is_none() => {
                let Some(profile_root) = profile_root else {
                    self.error =
                        Some(tr("Open a local profile before starting its gateway.").into());
                    return Task::none();
                };
                self.generation += 1;
                let request = self.generation;
                self.busy = true;
                self.stopping = false;
                self.error = None;
                return Task::perform(
                    async move {
                        let owner = ensure_local(&profile_root, &provider)
                            .await
                            .map_err(|error| format!("{error:#}"))?;
                        let info = Info {
                            websocket_url: format!(
                                "ws://{}/api/ws",
                                owner.origin.trim_start_matches("http://")
                            ),
                            http_url: owner.origin.clone(),
                            profile_root,
                            owner,
                        };
                        Ok(info)
                    },
                    move |result| Action::Started(request, result),
                );
            }
            Action::Stop | Action::Restart => {
                let restart = matches!(action, Action::Restart);
                self.generation += 1;
                let request = self.generation;
                let owner = self.info.as_ref().map(|i| i.owner.clone());
                self.busy = true;
                self.stopping = true;
                self.error = None;
                return Task::perform(
                    async move {
                        if let Some(owner) = owner {
                            owner.stop().await.map_err(|error| format!("{error:#}"))
                        } else {
                            Ok(())
                        }
                    },
                    move |result| Action::Stopped(request, restart, result),
                );
            }
            Action::Started(request, result) if request == self.generation => {
                self.busy = false;
                self.stopping = false;
                match result {
                    Ok(info) => {
                        self.info = Some(info);
                        self.details = None;
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            Action::Stopped(request, restart, result) if request == self.generation => {
                self.busy = false;
                self.stopping = false;
                if result.is_ok() {
                    self.info = None;
                    self.details = None;
                }
                match result {
                    Ok(()) if restart => return Task::done(Action::Start),
                    Ok(()) => {}
                    Err(error) => self.error = Some(error),
                }
            }
            Action::Discover if !self.busy && self.info.is_some() => {
                self.generation += 1;
                let request = self.generation;
                let owner = self.info.as_ref().map(|i| i.owner.clone());
                self.busy = true;
                self.error = None;
                self.notice = None;
                return Task::perform(
                    async move {
                        let owner = owner.ok_or_else(|| tr("No gateway connection.").to_owned())?;
                        let client = GatewayClient::new(ClientOptions {
                            connect_timeout: Duration::from_secs(5),
                            request_timeout: Duration::from_secs(10),
                            ..ClientOptions::default()
                        });
                        let result = async {
                            owner
                                .connect(&client)
                                .await
                                .map_err(|error| error.to_string())?;
                            let methods = client
                                .request("rpc.discover", json!({}))
                                .await
                                .map_err(|error| error.to_string())?;
                            let runtime = client
                                .request("runtime.describe", json!({}))
                                .await
                                .map_err(|error| error.to_string())?;
                            Ok(json!({"runtime":runtime,"discovery":methods}))
                        }
                        .await;
                        client.close();
                        result
                    },
                    move |result| Action::Discovered(request, result),
                );
            }
            Action::Discovered(request, result) if request == self.generation => {
                self.busy = false;
                match result {
                    Ok(details) => self.details = Some(details),
                    Err(error) => self.error = Some(error),
                }
            }
            Action::CopyAddress => {
                if let Some(info) = &self.info {
                    return iced::clipboard::write(info.websocket_url.clone());
                }
            }
            Action::EnrollOwner if self.info.is_some() && !self.busy => {
                let info = self.info.as_ref().unwrap().clone();
                self.busy = true;
                self.error = None;
                self.notice = None;
                return Task::perform(
                    async move {
                        let token = info
                            .owner
                            .local_token()
                            .await
                            .map_err(|e| format!("{e:#}"))?;
                        let response = reqwest::Client::new()
                            .get(format!("{}/api/status", info.http_url))
                            .bearer_auth(&token)
                            .send()
                            .await
                            .map_err(|e| e.to_string())?;
                        if !response.status().is_success() {
                            return Err(crate::tr_format!(
                                "Could not check owner enrollment ({}).",
                                "无法检查所有者注册状态（{}）。",
                                "無法檢查擁有者註冊狀態（{}）。",
                                response.status()
                            ));
                        }
                        let status: Value = response.json().await.map_err(|e| e.to_string())?;
                        if status["oauth_owner_enrolled"] == true {
                            return Err(tr("An OAuth owner is already enrolled.").into());
                        }
                        super::gateway_oauth::mercury_sign_in(
                            info.profile_root,
                            info.http_url,
                            Some(token),
                            true,
                        )
                        .await
                    },
                    Action::Enrolled,
                );
            }
            Action::Enrolled(result) => {
                self.busy = false;
                match result {
                    Ok(()) => self.notice = Some(tr("Google owner enrolled.").into()),
                    Err(error) => self.error = Some(error),
                }
            }
            Action::CopyToken if self.info.is_some() => {
                let owner = self.info.as_ref().map(|i| i.owner.clone());
                return Task::perform(
                    async move {
                        let owner = owner.ok_or_else(|| tr("No gateway connection.").to_owned())?;
                        owner.local_token().await.map_err(|e| format!("{e:#}"))
                    },
                    Action::Token,
                );
            }
            Action::Token(result) => match result {
                Ok(token) => return iced::clipboard::write(token),
                Err(error) => self.error = Some(error),
            },
            _ => {}
        }
        Task::none()
    }
}

pub(super) async fn catalog_request(
    profile_root: PathBuf,
    provider: Config,
    method: &'static str,
    params: Value,
) -> Result<Value, String> {
    let owner = ensure_local(&profile_root, &provider)
        .await
        .map_err(|error| format!("{error:#}"))?;
    let client = GatewayClient::new(ClientOptions {
        connect_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(30),
        ..ClientOptions::default()
    });
    let result = async {
        owner
            .connect(&client)
            .await
            .map_err(|error| error.to_string())?;
        client
            .request(method, params)
            .await
            .map_err(|error| error.to_string())
    }
    .await;
    client.close();
    result
}
