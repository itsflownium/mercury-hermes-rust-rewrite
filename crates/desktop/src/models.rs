//! Native model/account flows from stock0284ce17 model-picker and model settings.
mod picker;
pub(super) use picker::picker;
#[cfg(test)]
use picker::picker_title;
use picker::{
    model_detail_lines, shows_commandcode_studio_note, shows_opencode_go_usage, zdr_control,
};
mod endpoints;
pub(super) use endpoints::{endpoint_rows, provider_label};
use endpoints::{model_button, setting_input};
mod catalog;
use catalog::{catalog_groups, group_label, normalize};
mod endpoint_state;

use super::{
    Config, Mercury, Message, Preferences, Screen, Session, connections, remote, settings, ui,
};
use crate::appearance::text;
use crate::i18n::tr;
use iced::{
    Alignment, Border, Element, Fill, Length, Task,
    widget::{Space, button, column, container, responsive, row, scrollable, text_input, toggler},
};
use mercury_engine::{
    CLIPROXYAPI, OPENCODE_GO, ProviderKind,
    credentials::{EndpointProfile, EndpointStore, scope_for},
    models::{GenerationOptions, Model, provider_group_label},
    portal,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) mod cliproxyapi;
pub(super) mod fallbacks;

#[cfg(test)]
mod image_tests;

#[derive(Clone)]
pub(super) enum Action {
    Open,
    CapturedFocus(&'static str, bool),
    Close,
    Query(String),
    Refresh,
    /// A gateway reported that the selected profile's model catalog was replaced. The key names
    /// the route it arrived on, so an event for another machine, endpoint or profile is ignored.
    CatalogChanged(String),
    Loaded(CatalogRequest, Result<(String, Vec<Model>), String>),
    Select(String, Option<String>),
    CliproxyApi(cliproxyapi::Action),
    Fallback(fallbacks::Action),
    Preset(Preset),
    Name(String),
    SaveEndpoint,
    UseEndpoint(String),
    RemoveEndpoint(String),
    ApplyProvider(bool),
    Disconnect,
    Disconnected(Result<(), String>),
    Temperature(String),
    MaxOutput(String),
    Reasoning(String),
    SaveOptions,
    ResetOptions,
    ToggleZdr,
    RefreshUsage,
    UsageApplied(UsageRequest, Result<serde_json::Value, String>),
    UsageLoaded(
        UsageRequest,
        Result<mercury_engine::models::GoUsage, String>,
    ),
    ProviderPushed(Result<serde_json::Value, String>),
}
impl std::fmt::Debug for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProviderAction")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Preset {
    Nous,
    OpenRouter,
    OpenAi,
    Anthropic,
    OpenCodeGo,
    CommandCode,
    /// An endpoint the user describes from scratch: no name and no address to delete first.
    Custom,
    Ollama,
    LmStudio,
    LlamaCpp,
    Vllm,
    CliProxyApi,
}
impl Preset {
    pub fn name(self) -> &'static str {
        match self {
            Self::Nous => "Nous Portal",
            Self::OpenRouter => "OpenRouter",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::OpenCodeGo => "OpenCode Go",
            Self::CommandCode => "Command Code",
            Self::Custom => "",
            Self::Ollama => "Ollama",
            Self::LmStudio => "LM Studio",
            Self::LlamaCpp => "llama.cpp",
            Self::Vllm => "vLLM",
            Self::CliProxyApi => "CLIProxyAPI",
        }
    }
    /// The settings page a preset is set up on. Servers the user runs or names belong to Custom
    /// Endpoints, and a vendor that only needs a key belongs to API keys.
    fn page(self) -> settings::View {
        match self {
            Self::Nous => settings::View::Accounts,
            Self::Custom
            | Self::Ollama
            | Self::LmStudio
            | Self::LlamaCpp
            | Self::Vllm
            | Self::CliProxyApi => settings::View::CustomEndpoints,
            Self::OpenRouter
            | Self::OpenAi
            | Self::Anthropic
            | Self::OpenCodeGo
            | Self::CommandCode => settings::View::ApiKeys,
        }
    }
    fn base(self) -> &'static str {
        match self {
            Self::Nous => portal::INFERENCE,
            Self::OpenRouter => mercury_engine::OPENROUTER,
            Self::OpenAi => mercury_engine::OPENAI,
            Self::Anthropic => mercury_engine::ANTHROPIC,
            Self::OpenCodeGo => OPENCODE_GO,
            Self::CommandCode => mercury_engine::COMMANDCODE,
            Self::Custom => "",
            // Each local server's documented default address for its OpenAI-compatible API.
            Self::Ollama => "http://localhost:11434/v1",
            Self::LmStudio => "http://localhost:1234/v1",
            Self::LlamaCpp => "http://localhost:8080/v1",
            Self::Vllm => "http://localhost:8000/v1",
            Self::CliProxyApi => CLIPROXYAPI,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct SavedOptions {
    #[serde(default)]
    entries: Vec<OptionEntry>,
}
#[derive(Serialize, Deserialize)]
struct OptionEntry {
    scope: String,
    model: String,
    #[serde(default, skip_serializing_if = "ProviderKind::is_auto")]
    kind: ProviderKind,
    options: GenerationOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    endpoint: Option<String>,
}

/// A cached model list is revalidated on the next open once it is this old, so a reopened
/// picker shows the last list at once and then quietly asks the owner for a newer one.
const CATALOG_FRESH_FOR: Duration = Duration::from_secs(300);
/// A failed refresh waits this long before another open asks the owner again: an offline
/// provider must not be dialled once per open.
const CATALOG_RETRY_AFTER: Duration = Duration::from_secs(300);

fn catalog_is_stale(loaded: Option<Instant>, now: Instant) -> bool {
    loaded.is_none_or(|at| now.saturating_duration_since(at) >= CATALOG_FRESH_FOR)
}

fn catalog_backoff_active(retry_at: Option<Instant>, now: Instant) -> bool {
    retry_at.is_some_and(|at| now < at)
}

/// The identity a catalog reply belongs to: the profile, provider, endpoint and credential that
/// asked for it. A reply carrying another owner's key is a late answer to someone else's request.
fn catalog_key(profile: Option<&Path>, endpoint: Option<&str>, config: &Config) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    profile.hash(&mut hasher);
    config.kind.as_str().hash(&mut hasher);
    config.base_url.hash(&mut hasher);
    config.api_key.hash(&mut hasher);
    endpoint.hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct UsageRequest {
    id: uuid::Uuid,
    owner: u64,
    mode: connections::Mode,
    gateway: Option<String>,
}

impl UsageRequest {
    fn matches(&self, app: &Mercury) -> bool {
        self.owner == app.catalog_owner()
            && self.mode == app.connections.config.mode
            && self.gateway == app.chat.route_key()
    }
}

/// One catalog request, kept with the reply so a late answer can be matched to the owner that
/// asked for it instead of replacing a newer list.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct CatalogRequest {
    /// Bumped for every request; an older generation is a superseded answer.
    pub generation: u64,
    /// The provider scope the request was issued for.
    pub scope: String,
    /// Profile, provider, endpoint and credential that own the answer.
    pub owner: u64,
}

pub(super) struct State {
    usage_request: Option<UsageRequest>,
    usage_apply: Option<UsageRequest>,
    pub picker: bool,
    pub return_focus: Option<&'static str>,
    pub query: String,
    pub catalog: Vec<Model>,
    pub loading: bool,
    pub error: Option<String>,
    pub endpoints: Vec<EndpointProfile>,
    pub endpoint_name: String,
    pub cliproxyapi_group: cliproxyapi::GroupDraft,
    pub fallback: fallbacks::Draft,
    pub selected_endpoint: Option<String>,
    pub temperature: String,
    pub max_output: String,
    pub reasoning: String,
    pub options: GenerationOptions,
    pub usage: Option<mercury_engine::models::GoUsage>,
    pub usage_loading: bool,
    pub usage_error: Option<String>,
    pub disconnecting: bool,
    generation: u64,
    catalog_scope: Option<String>,
    catalog_endpoint: Option<String>,
    /// When the cached list was last confirmed by its owner; `None` means unknown or stale.
    catalog_at: Option<Instant>,
    /// A failed refresh waits until this instant before another open asks the owner again.
    catalog_retry_at: Option<Instant>,
    /// A catalog notification arrived while a refresh was in flight; one more follows its reply.
    catalog_pending: bool,
    /// Gateway selected when an explicit discovery started.
    catalog_apply_route: Option<remote::Route>,
    /// The in-flight catalog request only tests the endpoint form: its answer fills the list to
    /// choose from and saves nothing.
    catalog_draft: bool,
    /// The provider in use while the endpoint form is open, put back if the form is left unsaved.
    held: Option<ActiveProvider>,
    vault: Option<EndpointStore>,
    dir: Option<PathBuf>,
    saved: SavedOptions,
    options_readable: bool,
}
impl Default for State {
    fn default() -> Self {
        Self {
            picker: false,
            return_focus: None,
            query: String::new(),
            catalog: Vec::new(),
            loading: false,
            error: None,
            endpoints: Vec::new(),
            endpoint_name: String::new(),
            cliproxyapi_group: Default::default(),
            fallback: Default::default(),
            selected_endpoint: None,
            temperature: String::new(),
            max_output: String::new(),
            reasoning: String::new(),
            options: GenerationOptions::default(),
            usage: None,
            usage_loading: false,
            usage_request: None,
            usage_apply: None,
            usage_error: None,
            disconnecting: false,
            generation: 0,
            catalog_scope: None,
            catalog_endpoint: None,
            catalog_at: None,
            catalog_retry_at: None,
            catalog_pending: false,
            catalog_apply_route: None,
            catalog_draft: false,
            held: None,
            vault: None,
            dir: None,
            saved: SavedOptions::default(),
            options_readable: true,
        }
    }
}
/// The saved endpoint a starting session uses for `config`'s URL, filling in its key. The one the
/// last session chose wins over the first URL match, because two saved keys (two accounts) can share
/// one URL.
/// How preferences name a chosen account sign-in, beside saved endpoint IDs.
pub(super) fn account_choice(id: &str) -> String {
    format!("account:{id}")
}

/// The `provider.set` body for a remote gateway. A catalog-routed selection (OpenCode Go,
/// Command Code) carries the whole native route so sessions created without desktop options keep
/// the catalog's base URL and reasoning metadata, not just the protocol.
fn remote_provider_payload(config: &Config, options: &GenerationOptions) -> serde_json::Value {
    let mut body = serde_json::json!({
        "base_url": config.base_url.clone(),
        "model": config.model.clone(),
        "api_key": config.api_key.clone(),
        "kind": config.kind,
    });
    if config.kind.uses_catalog_route() {
        let route = options.native_route();
        if let Some(protocol) = route.protocol {
            body["protocol"] = serde_json::json!(protocol);
        }
        if let Some(base_url) = route.base_url {
            body["api_base_url"] = serde_json::json!(base_url);
        }
        if let Some(reasoning_field) = route.reasoning_field {
            body["reasoning_field"] = serde_json::json!(reasoning_field);
        }
        if !route.reasoning_efforts.is_empty() {
            body["reasoning_efforts"] = serde_json::json!(route.reasoning_efforts);
        }
        if config.kind.is_commandcode() {
            body["zdr"] = serde_json::json!(route.zdr);
        }
    }
    body
}

fn restore_endpoint(
    vault: &EndpointStore,
    endpoints: &[EndpointProfile],
    config: &mut Config,
    endpoint: Option<&str>,
) -> anyhow::Result<Option<EndpointProfile>> {
    // A chosen account sign-in for this URL keeps authenticating with the account, not with a
    // saved key that happens to share its URL.
    if let Some(id) = endpoint.and_then(|choice| choice.strip_prefix("account:"))
        && mercury_engine::accounts::for_base_url(&config.base_url)
            .is_some_and(|account| account.id == id)
    {
        return Ok(None);
    }
    if config.kind == ProviderKind::CliProxyApi
        && config.cliproxyapi.is_some()
        && endpoint.is_none()
    {
        return Ok(None);
    }
    let wanted = scope_for(&config.base_url, config.kind).ok();
    let matches = |entry: &&EndpointProfile| {
        entry.kind == config.kind
            && wanted.is_some()
            && scope_for(&entry.base_url, entry.kind).ok() == wanted
    };
    let profile = endpoint
        .and_then(|id| endpoints.iter().find(|entry| entry.id == id))
        .filter(matches)
        .or_else(|| endpoints.iter().find(matches))
        .cloned();
    if !portal::is_portal(&config.base_url)
        && config.api_key.is_empty()
        && config.cliproxyapi.is_none()
        && let Some(profile) = &profile
    {
        let saved = vault.config(&profile.id)?;
        config.api_key = saved.api_key;
        config.cliproxyapi = saved.cliproxyapi;
    }
    Ok(profile)
}

fn saved_native_route(profile: &EndpointProfile) -> mercury_engine::models::NativeRoute {
    profile
        .native
        .clone()
        .unwrap_or_else(|| mercury_engine::models::NativeRoute {
            protocol: profile.protocol.clone(),
            ..Default::default()
        })
}

/// The provider the chats use: what a message is sent with.
pub(super) struct ActiveProvider {
    config: Config,
    selected_endpoint: Option<String>,
    endpoint_name: String,
    options: GenerationOptions,
}

impl ActiveProvider {
    /// The saved endpoint was removed. A provider that used it keeps its address and model and
    /// loses the key and the selection, so it cannot bring the removed credential back.
    fn forget_endpoint(&mut self, id: &str) {
        if self.selected_endpoint.as_deref() == Some(id) {
            self.config.api_key.clear();
            self.config.cliproxyapi = None;
            self.selected_endpoint = None;
        }
    }
}

/// What one message means for the endpoint form, noted before the message is applied.
pub(super) struct EndpointDraft {
    /// The provider in use, when the form was not open yet.
    active: Option<ActiveProvider>,
    /// The message chooses a saved endpoint to use, which is not a draft.
    uses_saved: bool,
}

pub(super) fn image_endpoint(config: &Config) -> Option<String> {
    let scope = scope_for(&config.base_url, config.kind).ok()?;
    if portal::is_portal(&scope) && config.api_key.is_empty() {
        if !config.kind.is_auto() {
            return None;
        }
        let endpoint = portal::current_inference_endpoint()?;
        let endpoint = scope_for(&endpoint, config.kind).ok()?;
        // The welcome host chooses its own model instead of the desktop's selection.
        return (endpoint != portal::WELCOME).then_some(endpoint);
    }
    Some(scope)
}

impl Mercury {
    pub(super) fn discover_models(&mut self) -> Task<Message> {
        self.load_model_catalog(true)
    }

    /// Lists the models of an endpoint the user just saved or chose to use, and applies the route
    /// its catalog recommends. Any other request made from the endpoint form is only a test.
    fn discover_saved_models(&mut self) -> Task<Message> {
        let listing = self.discover_models();
        self.models.catalog_draft = false;
        listing
    }

    /// The Custom Endpoints form is open. What is typed, tested or picked there is a draft: the
    /// vault, the model in use and a remote gateway change when the user saves, and not before.
    pub(super) fn drafting_endpoint(&self) -> bool {
        self.screen == Screen::Provider && self.settings_view == settings::View::CustomEndpoints
    }

    fn active_provider(&self) -> ActiveProvider {
        ActiveProvider {
            config: self.config.clone(),
            selected_endpoint: self.models.selected_endpoint.clone(),
            endpoint_name: self.models.endpoint_name.clone(),
            options: self.models.options.clone(),
        }
    }

    pub(super) fn endpoint_draft(&self, message: &Message) -> EndpointDraft {
        EndpointDraft {
            active: (!self.drafting_endpoint()).then(|| self.active_provider()),
            uses_saved: matches!(message, Message::Models(Action::UseEndpoint(_))),
        }
    }

    /// Keeps the endpoint form a draft across one message. Opening the form holds the provider
    /// that was in use, and leaving it puts that provider back, so a message sent afterwards
    /// never goes to an address that was only typed or tested. Saving, or choosing a saved
    /// endpoint to use, replaces what is held. Returns whether the message only moved the draft,
    /// so the chat's settings are not applied again for it.
    pub(super) fn settle_endpoint_draft(&mut self, draft: EndpointDraft) -> bool {
        let drafting = self.drafting_endpoint();
        let mut restored = false;
        match (draft.active, drafting) {
            (Some(active), true) => self.models.held = Some(active),
            (None, false) => {
                if let Some(active) = self.models.held.take() {
                    restored = true;
                    self.config = active.config;
                    self.models.selected_endpoint = active.selected_endpoint;
                    self.models.endpoint_name = active.endpoint_name;
                    self.models.cliproxyapi_group = Default::default();
                    self.models.invalidate();
                    self.models.restore_catalog(&self.config);
                    self.models.options = active.options;
                    self.models.show_options();
                }
            }
            _ => {}
        }
        restored || (drafting && !draft.uses_saved)
    }

    /// The form's provider was saved or chosen for use: it is what leaving the form keeps.
    fn commit_endpoint_draft(&mut self) {
        if self.models.held.is_some() {
            self.models.held = Some(self.active_provider());
        }
    }

    /// Stops using a removed endpoint, in the provider in use and in the one held for leaving
    /// the form, so neither can send with its key again.
    fn forget_endpoint(&mut self, id: &str) {
        if self.models.selected_endpoint.as_deref() == Some(id) {
            self.config.api_key.clear();
            self.config.cliproxyapi = None;
            self.models.cliproxyapi_group = Default::default();
            self.models.selected_endpoint = None;
            self.models.invalidate();
        }
        if let Some(held) = &mut self.models.held {
            held.forget_endpoint(id);
        }
    }

    /// Takes the picked model. From the endpoint form it only fills the form in, like typing the
    /// model ID. Anywhere else it becomes the model in use, here and on a remote gateway.
    fn select_model(&mut self, id: String, group: Option<String>) -> Task<Message> {
        let listed = self.models.catalog.iter().any(|model| {
            model.id == id
                && group.as_ref().map_or(!model.group_only, |group| {
                    model.provider_groups.contains(group)
                })
        });
        if !listed && !(self.is_portal() && id == portal::AUTO_MODEL && group.is_none()) {
            return Task::none();
        }
        // Enter on the row that is already chosen keeps the options the catalog gives
        // it and changes nothing this picker has to persist or push.
        let unchanged = id == self.config.model
            && group.as_deref() == self.models.options.provider_group.as_deref();
        self.config.model = id;
        self.models.load_options(&self.config);
        self.models.options.provider_group = group;
        let restore = self.close_model_picker();
        if unchanged || self.drafting_endpoint() {
            return restore;
        }
        let result = self.persist_provider(false).and_then(|()| {
            if matches!(self.config.kind, ProviderKind::CliProxyApi)
                || self.config.kind.uses_catalog_route()
            {
                self.models.save_options(&self.config)?;
            }
            Ok(())
        });
        let push = if let Err(error) = result {
            self.models.error = Some(error);
            Task::none()
        } else if self.running {
            self.hold_provider_push();
            Task::none()
        } else {
            self.note(tr("Model selected"));
            self.apply_with_usage(false)
        };
        Task::batch([restore, push])
    }

    fn load_model_catalog(&mut self, refresh: bool) -> Task<Message> {
        let key = match scope_for(&self.config.base_url, self.config.kind) {
            Ok(value) => value,
            Err(error) => {
                self.models.error = Some(error.to_string());
                return Task::none();
            }
        };
        self.models.generation = self.models.generation.wrapping_add(1);
        self.models.loading = true;
        self.models.catalog_apply_route = if refresh {
            self.catalog_gateway()
        } else {
            None
        };
        self.models.catalog_draft = self.drafting_endpoint();
        self.models.error = None;
        let request = CatalogRequest {
            generation: self.models.generation,
            scope: key,
            owner: self.catalog_owner(),
        };
        let config = self.config.clone();
        Task::perform(
            async move {
                mercury_engine::models::list_catalog_with_endpoint(config, refresh)
                    .await
                    .map_err(|e| format!("{e:#}"))
            },
            move |result| Message::Models(Action::Loaded(request.clone(), result)),
        )
    }
    fn catalog_gateway(&self) -> Option<remote::Route> {
        let root = self.library.as_ref()?.root();
        remote::Route::selected(root, &self.connections).ok()
    }
    /// The profile, provider, endpoint and credential a catalog is listed for. A reply to another
    /// owner's request must not replace this picker's list.
    pub(super) fn catalog_owner(&self) -> u64 {
        catalog_key(
            self.library.as_ref().map(|library| library.root()),
            self.models.selected_endpoint.as_deref(),
            &self.config,
        )
    }
    /// What this picker's in-flight catalog request would be now, so a reply can be matched to it.
    pub(super) fn catalog_request(&self) -> CatalogRequest {
        CatalogRequest {
            generation: self.models.generation,
            scope: scope_for(&self.config.base_url, self.config.kind).unwrap_or_default(),
            owner: self.catalog_owner(),
        }
    }
    /// A cached list is shown at once; a missing or stale one asks the owner, once, unless the
    /// last attempt failed recently. Opening the picker never dials a gateway or another machine.
    fn revalidate_catalog_if_due(&mut self, now: Instant) -> Task<Message> {
        if self.models.loading {
            return Task::none();
        }
        let stale = self.models.catalog.is_empty() || catalog_is_stale(self.models.catalog_at, now);
        if !stale || catalog_backoff_active(self.models.catalog_retry_at, now) {
            return Task::none();
        }
        self.load_model_catalog(false)
    }
    /// Saving or selecting a provider while connected remotely also applies it
    /// to the gateway that is actually running the chats.
    pub(super) fn push_provider_to_remote(&mut self) -> Task<Message> {
        match self.connections.config.mode {
            connections::Mode::Local | connections::Mode::Cloud => return Task::none(),
            connections::Mode::Remote | connections::Mode::Ssh => {}
        }
        if self.is_portal() {
            self.models.error = Some(tr("Nous Portal sign-in stays local; save the remote gateway's own endpoint and key instead.").into());
            return Task::none();
        }
        let conn = match self.chat_connection() {
            Ok(conn) => conn,
            Err(error) => {
                self.models.error = Some(error);
                return Task::none();
            }
        };
        let body = remote_provider_payload(&self.config, &self.models.options);
        Task::perform(
            async move { conn.request("provider.set", body).await },
            |result| Message::Models(Action::ProviderPushed(result)),
        )
    }
    fn begin_usage(&mut self) -> UsageRequest {
        let request = UsageRequest {
            id: uuid::Uuid::new_v4(),
            owner: self.catalog_owner(),
            mode: self.connections.config.mode,
            gateway: self.chat.route_key(),
        };
        self.models.usage_request = Some(request.clone());
        self.models.usage_loading = true;
        self.models.usage_error = None;
        self.models.usage = None;
        request
    }

    #[cfg(test)]
    fn current_usage(&self, request: &UsageRequest) -> bool {
        self.models.usage_request.as_ref() == Some(request) && request.matches(self)
    }

    fn usage_blocked(&self) -> bool {
        self.models
            .usage_apply
            .as_ref()
            .is_some_and(|r| r.matches(self))
    }

    fn usage_display(&self) -> (bool, bool, bool) {
        let current = self
            .models
            .usage_request
            .as_ref()
            .is_some_and(|r| r.matches(self));
        let loading = current && self.models.usage_loading;
        (
            current,
            loading,
            !self.running && !loading && !self.usage_blocked(),
        )
    }

    fn usage_error(&self, current: bool) -> Option<&str> {
        if current {
            self.models.usage_error.as_deref()
        } else {
            self.usage_blocked()
                .then(|| tr("Apply provider settings on the gateway to refresh usage."))
        }
    }

    fn apply_with_usage(&mut self, refresh: bool) -> Task<Message> {
        let push = self.push_provider_to_remote();
        if !matches!(
            self.connections.config.mode,
            connections::Mode::Remote | connections::Mode::Ssh
        ) {
            return if refresh {
                self.refresh_opencode_usage()
            } else {
                push
            };
        }
        if self.config.kind != ProviderKind::OpenCodeGo {
            return push;
        }
        // Even a cold catalog can finish before provider.set. Keep reads blocked until it succeeds.
        let request = self.begin_usage();
        self.models.usage_apply = Some(request.clone());
        if push.units() == 0 {
            self.models.usage_loading = false;
            self.models.usage_error = self.models.error.clone();
            return push;
        }
        push.map(move |message| match message {
            Message::Models(Action::ProviderPushed(result)) => {
                Message::Models(Action::UsageApplied(request.clone(), result))
            }
            other => other,
        })
    }

    fn usage_applied(
        &mut self,
        request: UsageRequest,
        result: Result<serde_json::Value, String>,
    ) -> Task<Message> {
        if self.models.usage_apply.as_ref() != Some(&request) {
            return Task::none();
        }
        let refresh = result.is_ok();
        if self.models.usage_request.as_ref() == Some(&request) {
            self.models.usage_loading = false;
            self.models.usage_error = result.as_ref().err().cloned();
        }
        if refresh {
            self.models.usage_apply = None;
        }
        if !request.matches(self) {
            return Task::none();
        }
        let push = self.models_update(Action::ProviderPushed(result));
        if refresh {
            Task::batch([push, self.refresh_opencode_usage()])
        } else {
            push
        }
    }

    fn usage_loaded(
        &mut self,
        request: UsageRequest,
        result: Result<mercury_engine::models::GoUsage, String>,
    ) {
        if !self.models.usage_loading || self.models.usage_request.as_ref() != Some(&request) {
            return;
        }
        self.models.usage_loading = false;
        if !request.matches(self) {
            return;
        }
        match result {
            Ok(usage) => {
                self.models.usage = Some(usage);
                self.models.usage_error = None;
            }
            Err(error) => {
                self.models.usage = None;
                self.models.usage_error = Some(error);
            }
        }
    }

    fn refresh_opencode_usage(&mut self) -> Task<Message> {
        if self.usage_blocked() {
            return Task::none();
        }
        self.models.usage_error = None;
        if self.config.kind != ProviderKind::OpenCodeGo {
            self.models.usage = None;
            self.models.usage_request = None;
            self.models.usage_loading = false;
            return Task::none();
        }
        match self.connections.config.mode {
            connections::Mode::Remote | connections::Mode::Ssh => {
                let conn = match self.chat_connection() {
                    Ok(conn) => conn,
                    Err(error) => {
                        let request = self.begin_usage();
                        self.usage_loaded(request, Err(error));
                        return Task::none();
                    }
                };
                let request = self.begin_usage();
                Task::perform(
                    async move {
                        conn.request("provider.usage", serde_json::json!({}))
                            .await
                            .and_then(|value| {
                                serde_json::from_value(value).map_err(|error| {
                                    crate::tr_format!(
                                        "Invalid OpenCode Go usage: {error}",
                                        "OpenCode Go 用量无效：{error}",
                                        "OpenCode Go 用量無效：{error}"
                                    )
                                })
                            })
                    },
                    move |result| Message::Models(Action::UsageLoaded(request.clone(), result)),
                )
            }
            connections::Mode::Local | connections::Mode::Cloud => {
                let config = self.config.clone();
                let request = self.begin_usage();
                Task::perform(
                    async move {
                        mercury_engine::models::opencode_go_usage(config)
                            .await
                            .map_err(|error| format!("{error:#}"))
                    },
                    move |result| Message::Models(Action::UsageLoaded(request.clone(), result)),
                )
            }
        }
    }

    fn refresh_perception_runtime(&self) -> Task<Message> {
        #[cfg(feature = "reliquary")]
        if let Some(library) = self.library.as_ref()
            && mercury_reliquary_plugin::switchboard_config(library.root()).is_ok_and(|config| {
                config
                    .model(mercury_reliquary_plugin::ModelSlot::GeneralDecision)
                    .is_some()
            })
        {
            return self.sync_workspace_memory(library.root().to_owned());
        }
        Task::none()
    }

    pub(super) fn close_model_picker(&mut self) -> Task<Message> {
        self.models.picker = false;
        match self.models.return_focus.take() {
            Some(id) => iced::widget::operation::focus(id),
            None => Task::none(),
        }
    }

    pub(super) fn models_update(&mut self, action: Action) -> Task<Message> {
        match action {
            Action::Open => {
                if self.models.picker {
                    return iced::widget::operation::focus(SEARCH_INPUT);
                }
                self.models.picker = true;
                self.models.query.clear();
                // Fallback target when a button click already cleared input focus; a live
                // `is_focused` match from `FOCUS_TARGETS` overrides this before dismissal.
                self.models.return_focus = if self.screen == Screen::Chat || self.hud.on {
                    Some(super::COMPOSER_ID)
                } else if self.screen == Screen::Provider
                    && self.settings_view == settings::View::Models
                {
                    Some(MODEL_ID_INPUT)
                } else if self.screen == Screen::Provider
                    && matches!(
                        self.settings_view,
                        settings::View::ApiKeys | settings::View::CustomEndpoints
                    )
                {
                    Some(settings::PROVIDER_MODEL_INPUT)
                } else {
                    None
                };
                let probe = Task::batch(FOCUS_TARGETS.into_iter().map(|id| {
                    iced::widget::operation::is_focused(id)
                        .map(move |focused| Message::Models(Action::CapturedFocus(id, focused)))
                }));
                let capture_then_focus = probe.chain(iced::widget::operation::focus(SEARCH_INPUT));
                // The cached list is drawn immediately; a cold or stale one revalidates once
                // without touching the current model, the search or the focus.
                let revalidate = self.revalidate_catalog_if_due(Instant::now());
                return Task::batch([revalidate, capture_then_focus]);
            }
            Action::CapturedFocus(id, true) if self.models.picker => {
                self.models.return_focus = Some(id);
            }
            Action::CapturedFocus(_, _) => {}
            Action::Close => return self.close_model_picker(),
            Action::Query(value) => self.models.query = value,
            Action::Refresh => {
                // The explicit control asks again now, even after a failed refresh.
                self.models.catalog_retry_at = None;
                return self.discover_models();
            }
            Action::CatalogChanged(route) => {
                // A notification for another machine, endpoint or profile owns another list.
                if route != self.chat.route_event_key() {
                    return Task::none();
                }
                // The list this picker holds is stale now. An open picker revalidates it in
                // place; a closed one does so on its next open, so a notification never wakes
                // anything or spends a request on a picker nobody is looking at.
                self.models.catalog_at = None;
                if !self.models.picker {
                    return Task::none();
                }
                if self.models.loading {
                    // One trailing revalidation covers every notification that landed mid-flight.
                    self.models.catalog_pending = true;
                    return Task::none();
                }
                let now = Instant::now();
                if catalog_backoff_active(self.models.catalog_retry_at, now) {
                    return Task::none();
                }
                self.models.catalog_retry_at = None;
                return self.load_model_catalog(false);
            }
            Action::Loaded(request, result) => {
                // A late answer for another profile, endpoint or account, or for a request this
                // picker already superseded, must not replace the newer list or its loading state.
                if request != self.catalog_request() {
                    return Task::none();
                }
                self.models.loading = false;
                let coalesced = std::mem::take(&mut self.models.catalog_pending);
                let gateway = self.models.catalog_apply_route.take();
                let remote = matches!(
                    self.connections.config.mode,
                    connections::Mode::Remote | connections::Mode::Ssh
                );
                // A passive refresh reads the desktop's provider. It cannot establish ownership
                // of the remote route, especially after a different client changed the gateway.
                // Nor can a test of the endpoint form: that route is not saved yet.
                let draft = std::mem::take(&mut self.models.catalog_draft);
                let apply_route = !draft
                    && (!remote
                        || (!coalesced && gateway.is_some() && gateway == self.catalog_gateway()));
                let mut next = Task::none();
                match result {
                    Ok((endpoint, catalog)) => {
                        self.models.catalog = catalog;
                        self.models.catalog_scope = Some(request.scope.clone());
                        self.models.catalog_endpoint = scope_for(&endpoint, self.config.kind).ok();
                        self.models.catalog_at = Some(Instant::now());
                        self.models.catalog_retry_at = None;
                        self.models.error = None;
                        self.portal_connected = portal::is_available();
                        if apply_route && self.config.kind.uses_catalog_route() {
                            let mut route_changed = false;
                            if let Some(model) = self
                                .models
                                .catalog
                                .iter()
                                .find(|model| model.id == self.config.model)
                            {
                                let before = self.models.options.native_route();
                                let protocol = model.recommended_api.clone();
                                self.models.options.api_protocol.clone_from(&protocol);
                                self.models.options.api_base_url = protocol
                                    .as_deref()
                                    .and_then(|protocol| model.api.get(protocol))
                                    .and_then(|api| api.base_url.clone());
                                self.models.options.reasoning_field = protocol
                                    .as_deref()
                                    .and_then(|protocol| model.reasoning_field(protocol))
                                    .map(str::to_owned);
                                self.models.options.reasoning_efforts =
                                    model.reasoning_efforts.clone();
                                if let Err(error) = self.models.save_options(&self.config) {
                                    self.models.error = Some(error);
                                }
                                if let Some(id) = self.models.selected_endpoint.clone() {
                                    let route = self.models.options.native_route();
                                    let vault = self.models.vault.clone();
                                    if let Some(vault) = vault
                                        && let Err(error) = vault
                                            .set_route(&id, (!route.is_empty()).then_some(&route))
                                    {
                                        self.models.error = Some(error.to_string());
                                    }
                                }
                                // Only a route the gateway does not already hold is worth pushing:
                                // an unchanged recommendation leaves the gateway record alone.
                                route_changed = self.models.options.native_route() != before;
                            }
                            // A refreshed catalog can change `recommended_api`; push the new
                            // route so the gateway's endpoint record is not left stale.
                            next = if should_push_provider_route(
                                route_changed,
                                self.models.selected_endpoint.is_some(),
                            ) {
                                self.apply_with_usage(self.config.kind == ProviderKind::OpenCodeGo)
                            } else {
                                self.refresh_opencode_usage()
                            };
                        }
                    }
                    Err(error) => {
                        if self.is_portal()
                            && (error.contains("HTTP 401") || error.contains("HTTP 403"))
                        {
                            self.portal_connected = false;
                        }
                        // The cached list stays on screen; the next open waits out the backoff
                        // instead of dialling an offline provider again.
                        self.models.catalog_retry_at = Some(Instant::now() + CATALOG_RETRY_AFTER);
                        self.models.error = Some(error);
                    }
                }
                if coalesced && self.models.error.is_none() {
                    next = Task::batch([next, self.load_model_catalog(false)]);
                }
                return next;
            }
            Action::Select(id, group) => return self.select_model(id, group),
            Action::CliproxyApi(action)
                if !self.running && self.config.kind == ProviderKind::CliProxyApi =>
            {
                cliproxyapi::update(self, action);
            }
            Action::Fallback(action) if !self.running => fallbacks::update(self, action),
            Action::Preset(preset) if !self.running => {
                self.settings_view = preset.page();
                self.screen = Screen::Provider;
                self.config = Config {
                    kind: match preset {
                        Preset::CliProxyApi => ProviderKind::CliProxyApi,
                        Preset::OpenCodeGo => ProviderKind::OpenCodeGo,
                        Preset::CommandCode => ProviderKind::CommandCode,
                        _ => ProviderKind::Auto,
                    },
                    commandcode_env_zdr: None,
                    cliproxyapi: None,
                    base_url: preset.base().into(),
                    model: if preset == Preset::Nous {
                        portal::AUTO_MODEL.into()
                    } else if preset == Preset::OpenRouter {
                        mercury_engine::DEFAULT_MODEL.into()
                    } else {
                        String::new()
                    },
                    api_key: String::new(),
                };
                self.models.selected_endpoint = None;
                self.models.cliproxyapi_group = Default::default();
                self.models.endpoint_name = preset.name().into();
                if let Some(profile) = self
                    .models
                    .endpoints
                    .iter()
                    .find(|profile| {
                        preset != Preset::CliProxyApi
                            && profile.kind == self.config.kind
                            && scope_for(&profile.base_url, profile.kind).ok()
                                == scope_for(&self.config.base_url, self.config.kind).ok()
                    })
                    .cloned()
                {
                    return self.models_update(Action::UseEndpoint(profile.id));
                }
                self.models.invalidate();
                self.models.load_options(&self.config);
                if preset == Preset::Nous && self.portal_connected {
                    return self.discover_models();
                }
            }
            Action::Name(value) => self.models.endpoint_name = value,
            Action::UseEndpoint(id) if !self.running => {
                match self
                    .models
                    .vault
                    .as_ref()
                    .ok_or_else(|| tr("Private provider storage is unavailable").to_owned())
                    .and_then(|vault| vault.config(&id).map_err(|e| e.to_string()))
                {
                    Ok(config) => {
                        self.config = config;
                        self.models.cliproxyapi_group = Default::default();
                        self.models.selected_endpoint = Some(id.clone());
                        self.models.endpoint_name = self
                            .models
                            .endpoints
                            .iter()
                            .find(|entry| entry.id == id)
                            .map(|entry| entry.name.clone())
                            .unwrap_or_default();
                        self.models.invalidate();
                        self.models.restore_catalog(&self.config);
                        self.models.load_options(&self.config);
                        if self.config.kind.uses_catalog_route()
                            && let Some(profile) = self
                                .models
                                .endpoints
                                .iter()
                                .find(|profile| profile.id == id)
                        {
                            self.models
                                .options
                                .fill_native_route(&saved_native_route(profile));
                        }
                        if let Err(error) = Preferences::save(&self.config, Some(&id)) {
                            self.models.error = Some(error);
                        }
                        self.commit_endpoint_draft();
                        let discover = if self.models.catalog_scope.is_none() {
                            self.discover_saved_models()
                        } else {
                            Task::none()
                        };
                        let usage = should_refresh_go_usage(
                            self.config.kind,
                            self.models.catalog_scope.is_some(),
                        );
                        return Task::batch([discover, self.apply_with_usage(usage)]);
                    }
                    Err(error) => self.models.error = Some(error),
                }
            }
            Action::RemoveEndpoint(id) if !self.running => {
                let result = self
                    .models
                    .vault
                    .as_ref()
                    .ok_or_else(|| tr("Private provider storage is unavailable").to_owned())
                    .and_then(|vault| vault.remove(&id).map_err(|e| e.to_string()));
                match result {
                    Ok(()) => {
                        self.forget_endpoint(&id);
                        self.models.reload_endpoints();
                        self.note(tr("Endpoint disconnected"));
                        return self.refresh_perception_runtime();
                    }
                    Err(error) => self.models.error = Some(error),
                }
            }
            Action::SaveEndpoint | Action::ApplyProvider(_) if !self.running => {
                let close = matches!(action, Action::ApplyProvider(true));
                match self.persist_provider(close) {
                    Ok(()) => {
                        self.note(tr("Provider settings saved"));
                        let refresh = self.refresh_perception_runtime();
                        let push = self.apply_with_usage(false);
                        if !close {
                            return Task::batch([self.discover_saved_models(), refresh, push]);
                        }
                        return Task::batch([refresh, push]);
                    }
                    Err(error) => self.models.error = Some(error),
                }
            }
            Action::Disconnect if !self.running && !self.models.disconnecting => {
                if let Some(cancel) = self.portal_cancel.take() {
                    cancel.cancel();
                }
                self.portal_id = self.portal_id.wrapping_add(1);
                self.portal_login = None;
                self.portal_starting = false;
                self.models.disconnecting = true;
                return Task::perform(
                    async { portal::disconnect().await.map_err(|e| e.to_string()) },
                    |result| Message::Models(Action::Disconnected(result)),
                );
            }
            Action::Disconnected(result) => {
                self.models.disconnecting = false;
                match result {
                    Ok(()) => {
                        self.portal_connected = false;
                        if self.is_portal() {
                            self.config.api_key.clear();
                            self.models.invalidate();
                        }
                        self.note(tr("Nous Portal disconnected"));
                    }
                    Err(error) => self.models.error = Some(error),
                }
            }
            Action::Temperature(value) => self.models.temperature = value,
            Action::MaxOutput(value) => self.models.max_output = value,
            Action::Reasoning(value) => self.models.reasoning = value,
            Action::ResetOptions if !self.running => {
                self.models.error = None;
                self.models.options = GenerationOptions {
                    provider_group: self.models.options.provider_group.take(),
                    api_protocol: self.models.options.api_protocol.take(),
                    api_base_url: self.models.options.api_base_url.take(),
                    reasoning_field: self.models.options.reasoning_field.take(),
                    reasoning_efforts: std::mem::take(&mut self.models.options.reasoning_efforts),
                    zdr: self.models.options.zdr,
                    ..Default::default()
                };
                self.models.temperature.clear();
                self.models.max_output.clear();
                self.models.reasoning.clear();
                if let Err(error) = self.models.save_options(&self.config) {
                    self.models.error = Some(error);
                } else {
                    self.note(tr("Model defaults restored"));
                }
            }
            Action::ToggleZdr if !self.running && self.config.kind.is_commandcode() => {
                self.models.error = None;
                self.models.options.zdr = !self.models.options.zdr;
                if let Err(error) = self.models.save_options(&self.config) {
                    self.models.error = Some(error);
                } else if let (Some(vault), Some(id)) = (
                    self.models.vault.clone(),
                    self.models.selected_endpoint.clone(),
                ) {
                    let route = self.models.options.native_route();
                    if let Err(error) = vault.set_route(&id, Some(&route)) {
                        self.models.error = Some(error.to_string());
                    }
                }
                let push = self.push_provider_to_remote();
                return push;
            }
            Action::SaveOptions if !self.running => {
                self.models.error = None;
                let result = (|| -> Result<(), String> {
                    let model = self.models.current_model(&self.config).ok_or(tr(
                        "Refresh the model catalog before changing model options",
                    ))?;
                    let parse = |text: &str| -> Result<Option<f64>, String> {
                        if text.trim().is_empty() {
                            Ok(None)
                        } else {
                            text.trim()
                                .parse()
                                .map(Some)
                                .map_err(|_| tr("Enter a valid temperature").into())
                        }
                    };
                    let max = if self.models.max_output.trim().is_empty() {
                        None
                    } else {
                        Some(
                            self.models
                                .max_output
                                .trim()
                                .parse::<u32>()
                                .map_err(|_| tr("Enter a whole number of output tokens"))?,
                        )
                    };
                    if let (Some(max), Some(limit)) = (max, model.max_output_tokens) {
                        if u64::from(max) > limit {
                            return Err(crate::tr_format!(
                                "This model supports at most {limit} output tokens",
                                "此模型最多支持输出 {limit} 个词元",
                                "此模型最多支援輸出 {limit} 個Token"
                            ));
                        }
                    }
                    let supported_max =
                        model.supports("max_tokens") || model.supports("max_completion_tokens");
                    self.models.options = GenerationOptions {
                        temperature: if model.supports("temperature") {
                            parse(&self.models.temperature)?
                        } else {
                            None
                        },
                        max_output_tokens: if supported_max { max } else { None },
                        fast: model.supports("service_tier") && self.models.options.fast,
                        reasoning_effort: if (model.supports("reasoning")
                            || model.supports("reasoning_effort"))
                            && !self.models.reasoning.is_empty()
                        {
                            Some(self.models.reasoning.clone())
                        } else {
                            None
                        },
                        provider_group: self.models.options.provider_group.clone(),
                        reasoning_object: model.supports("reasoning"),
                        max_completion_tokens: model.supports("max_completion_tokens")
                            && !model.supports("max_tokens"),
                        api_protocol: self.models.options.api_protocol.clone(),
                        api_base_url: self.models.options.api_base_url.clone(),
                        reasoning_field: self.models.options.reasoning_field.clone(),
                        reasoning_efforts: self.models.options.reasoning_efforts.clone(),
                        zdr: self.models.options.zdr,
                        ..Default::default()
                    };
                    self.models.save_options(&self.config)
                })();
                match result {
                    Ok(()) => self.note(tr("Model settings saved")),
                    Err(error) => self.models.error = Some(error),
                }
            }
            Action::RefreshUsage if !self.running => return self.refresh_opencode_usage(),
            Action::UsageApplied(request, result) => return self.usage_applied(request, result),
            Action::UsageLoaded(request, result) => self.usage_loaded(request, result),
            Action::ProviderPushed(result) => match result {
                Ok(_) => {
                    self.note(tr("Provider applied to the remote gateway"));
                    return self.refresh_gateway_chat();
                }
                Err(error) => self.models.error = Some(error),
            },
            _ => {}
        }
        Task::none()
    }
    fn persist_provider(&mut self, close: bool) -> Result<(), String> {
        self.config.validate().map_err(|e| e.to_string())?;
        if !self.is_portal() {
            let name = if self.models.endpoint_name.trim().is_empty() {
                tr("Custom endpoint")
            } else {
                &self.models.endpoint_name
            };
            let vault = self
                .models
                .vault
                .as_ref()
                .ok_or(tr("Private provider storage is unavailable"))?;
            let saved = vault
                .save(self.models.selected_endpoint.as_deref(), name, &self.config)
                .map_err(|e| e.to_string())?;
            let route = self
                .config
                .kind
                .uses_catalog_route()
                .then(|| self.models.options.native_route())
                .unwrap_or_default();
            vault
                .set_route(&saved.id, (!route.is_empty()).then_some(&route))
                .map_err(|e| e.to_string())?;
            self.models.selected_endpoint = Some(saved.id);
            self.models.reload_endpoints();
        }
        Preferences::save(&self.config, self.models.selected_endpoint.as_deref())?;
        self.commit_endpoint_draft();
        if close {
            self.screen = Screen::Chat;
            self.models.picker = false;
        }
        Ok(())
    }
}

pub(super) const MODEL_ID_INPUT: &str = "settings-model-id";
const TEMPERATURE_INPUT: &str = "settings-model-temperature";
const MAX_OUTPUT_INPUT: &str = "settings-model-max-output";

fn should_push_provider_route(route_changed: bool, has_endpoint: bool) -> bool {
    route_changed && has_endpoint
}

fn should_refresh_go_usage(kind: ProviderKind, has_scope: bool) -> bool {
    kind == ProviderKind::OpenCodeGo && has_scope
}

pub(super) fn model_rows<'a>(app: &'a Mercury, compact: bool) -> Element<'a, Message> {
    let p = ui::palette(app.dark);
    let fields = responsive(move |size| {
        let stacked = compact || size.width < 460.0;
        let control_width = if stacked { Fill } else { Length::Fixed(288.0) };
        let field = |label: &'static str, control: Element<'a, Message>| -> Element<'a, Message> {
            let label = text(label).size(13).width(Fill);
            if stacked {
                column![label, control].spacing(6).into()
            } else {
                row![label, control].align_y(Alignment::Center).into()
            }
        };
        let provider = button(
            row![
                text(provider_label(app)).size(13).width(Fill),
                ui::icon("chevron-right", 11, p.muted),
            ]
            .align_y(Alignment::Center),
        )
        .on_press(Message::SettingsView(settings::View::Accounts))
        .padding([7, 10])
        .width(control_width)
        .style(move |_, status| button::Style {
            background: Some(
                p.ink(if status == button::Status::Hovered {
                    0.07
                } else {
                    0.04
                })
                .into(),
            ),
            text_color: p.foreground,
            border: Border {
                color: p.ink(0.1),
                width: 1.0,
                radius: 3.0.into(),
            },
            ..Default::default()
        });
        // Open the searchable model picker so large provider catalogs can be filtered.
        let model_label = if app.models.loading && app.models.catalog.is_empty() {
            tr("Loading models…").to_owned()
        } else if app.config.kind == ProviderKind::CliProxyApi {
            let route = app
                .models
                .options
                .provider_group
                .as_deref()
                .map_or(tr("Default route"), |group| group_label(&app.config, group));
            format!("{route} · {}", app.models.model_label(&app.config))
        } else {
            app.models.model_label(&app.config).to_owned()
        };
        let picker: Element<'_, Message> = button(
            row![
                text(model_label).size(13).width(Fill),
                ui::icon("chevron-down", 11, p.muted),
            ]
            .align_y(Alignment::Center),
        )
        .on_press_maybe((!app.running).then_some(Message::Models(Action::Open)))
        .padding([7, 10])
        .width(control_width)
        .style(move |_, status| button::Style {
            background: Some(
                p.ink(if status == button::Status::Hovered {
                    0.07
                } else {
                    0.04
                })
                .into(),
            ),
            text_color: p.foreground,
            border: Border {
                color: p.ink(0.1),
                width: 1.0,
                radius: 3.0.into(),
            },
            ..Default::default()
        })
        .into();
        let label = column![
            text(tr("Model ID")).size(13),
            text(tr("The exact ID sent to the provider."))
                .size(11)
                .color(p.muted),
        ]
        .spacing(2)
        .width(Fill);
        let input = text_input(tr("Custom model ID"), &app.config.model)
            .id(MODEL_ID_INPUT)
            .on_input_maybe((!app.running).then_some(Message::Model))
            .size(12)
            .padding([7, 10])
            .width(Fill);
        let apply = container(
            button(text(tr("Use ID")).size(12))
                .on_press_maybe(
                    (!app.running).then_some(Message::Models(Action::ApplyProvider(false))),
                )
                .padding([7, 12]),
        )
        .width(if stacked { Fill } else { Length::Shrink })
        .align_x(iced::alignment::Horizontal::Right);
        // Row and Column diff the same child positions, keeping the input's state on resize.
        let manual: Element<'_, Message> = if stacked {
            column![label, column![input, apply].spacing(6)]
                .spacing(6)
                .into()
        } else {
            row![
                label,
                row![input, apply]
                    .spacing(6)
                    .align_y(Alignment::Center)
                    .width(control_width),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .into()
        };
        column![
            field(tr("Provider"), provider.into()),
            field(tr("Model"), picker),
            manual
        ]
        .spacing(8)
        .into()
    })
    .height(Length::Shrink);
    let mut content = column![fields].spacing(8);
    if app.config.kind.is_commandcode() {
        content = content.push(zdr_control(app));
    }
    if shows_commandcode_studio_note(app.config.kind) {
        content = content.push(
            text(tr(
                "Billing and usage are in Command Code Studio · https://commandcode.ai/studio",
            ))
            .size(11)
            .color(p.muted),
        );
    }
    if let Some(model) = app.models.current_model(&app.config) {
        for line in model_detail_lines(&model) {
            content = content.push(text(line).size(11).color(p.muted));
        }
        if shows_opencode_go_usage(app.config.kind) {
            let (current, loading, can_refresh) = app.usage_display();
            content = content.push(
                row![
                    text(tr("OpenCode Go usage")).size(12),
                    Space::new().width(Fill),
                    button(
                        text(if loading {
                            tr("Loading…")
                        } else {
                            tr("Refresh")
                        })
                        .size(11)
                    )
                    .on_press_maybe(can_refresh.then_some(Message::Models(Action::RefreshUsage)))
                    .padding([4, 8])
                    .style(button::text),
                ]
                .align_y(Alignment::Center),
            );
            if let Some(error) = app.usage_error(current) {
                content = content.push(text(error).size(11).color(p.muted));
            } else if let Some(usage) = app.models.usage.as_ref().filter(|_| current) {
                for (label, window) in [
                    (tr("5-hour limit"), usage.rolling.as_ref()),
                    (tr("Weekly limit"), usage.weekly.as_ref()),
                    (tr("Monthly limit"), usage.monthly.as_ref()),
                ] {
                    let Some(window) = window else { continue };
                    let percent = window
                        .percent
                        .map_or_else(|| "—".to_owned(), |percent| format!("{percent:.0}%"));
                    let status = if window.limited() {
                        tr("limit reached").to_owned()
                    } else {
                        window.status.clone().unwrap_or_else(|| "ok".into())
                    };
                    let reset = window
                        .resets_at
                        .as_deref()
                        .map(|reset| {
                            crate::tr_format!(
                                " · resets {reset}",
                                " · 重置时间 {reset}",
                                " · 重設時間 {reset}"
                            )
                        })
                        .unwrap_or_default();
                    content = content.push(
                        text(format!("{label}: {percent} · {status}{reset}"))
                            .size(11)
                            .color(p.muted),
                    );
                }
            }
        }
        if let Some(vision) = model.supports_vision {
            content = content.push(
                text(if vision {
                    tr("Image input supported")
                } else {
                    tr("Image input unavailable")
                })
                .size(11)
                .color(p.muted),
            );
        }
        if model.supports_pdf == Some(true) {
            content = content.push(text(tr("PDF input supported")).size(11).color(p.muted));
        }
        if model.supports_structured_output == Some(true) {
            content = content.push(
                text(tr("Structured output supported"))
                    .size(11)
                    .color(p.muted),
            );
        }
        if model.supports("temperature") {
            content = content.push(setting_input(
                TEMPERATURE_INPUT,
                tr("Temperature"),
                tr("Default"),
                &app.models.temperature,
                Action::Temperature,
                app.running,
            ));
        }
        if model.supports("max_tokens") || model.supports("max_completion_tokens") {
            content = content.push(setting_input(
                MAX_OUTPUT_INPUT,
                tr("Maximum output tokens"),
                tr("Default"),
                &app.models.max_output,
                Action::MaxOutput,
                app.running,
            ));
        }
        if model.supports("reasoning") || model.supports("reasoning_effort") {
            let mut choices = row![
                text(tr("Reasoning effort")).size(12),
                Space::new().width(Fill)
            ]
            .spacing(4)
            .align_y(Alignment::Center);
            let mut levels = vec![("", "Default")];
            if model.reasoning_efforts.is_empty() {
                levels.extend([("low", "Low"), ("medium", "Med"), ("high", "High")]);
            } else {
                if model.reasoning_efforts.iter().any(|level| level == "none") {
                    levels.push(("none", "Off"));
                }
                levels.extend(
                    super::reasoning::LEVELS
                        .into_iter()
                        .filter(|(id, _)| model.reasoning_efforts.iter().any(|level| level == id)),
                );
            }
            for (id, label) in levels {
                let active = app.models.reasoning == id;
                choices = choices.push(
                    button(text(tr(label)).size(11))
                        .on_press_maybe(
                            (!app.running).then_some(Message::Models(Action::Reasoning(id.into()))),
                        )
                        .padding([5, 8])
                        .style(move |theme, status| {
                            if active {
                                button::primary(theme, status)
                            } else {
                                button::text(theme, status)
                            }
                        }),
                );
            }
            content = content.push(choices);
        }
        if model.supports("temperature")
            || model.supports("max_tokens")
            || model.supports("max_completion_tokens")
            || model.supports("reasoning")
            || model.supports("reasoning_effort")
        {
            content = content.push(
                row![
                    button(text(tr("Reset to defaults")).size(11))
                        .on_press_maybe(
                            (!app.running).then_some(Message::Models(Action::ResetOptions))
                        )
                        .style(button::text),
                    Space::new().width(Fill),
                    button(text(tr("Save model settings")).size(12))
                        .on_press_maybe(
                            (!app.running).then_some(Message::Models(Action::SaveOptions))
                        )
                        .padding([6, 10])
                ]
                .spacing(8),
            );
        }
    }
    if let Some(error) = &app.models.error {
        content = content.push(text(error).size(12).color(p.muted));
    }
    content.into()
}

pub(super) const SEARCH_INPUT: &str = "models-search";
const FOCUS_TARGETS: [&str; 12] = [
    crate::commands::INPUT_ID,
    super::COMPOSER_ID,
    "mercury-session-search",
    MODEL_ID_INPUT,
    TEMPERATURE_INPUT,
    MAX_OUTPUT_INPUT,
    settings::SEARCH_INPUT,
    settings::PROVIDER_MODEL_INPUT,
    settings::PROVIDER_API_KEY_INPUT,
    settings::PROVIDER_ENDPOINT_NAME_INPUT,
    settings::PROVIDER_BASE_URL_INPUT,
    "mercury-terminal-surface",
];

#[cfg(test)]
mod tests;
