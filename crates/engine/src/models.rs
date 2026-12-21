//! Read-only model discovery and supported request options for native providers.
use crate::{Config, ProviderKind, accounts, portal, provider::Provider};
use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

mod cliproxyapi;
pub use cliproxyapi::{
    ConfiguredEndpoint, ModelRoute, ProviderCatalog, catalog_storage_root,
    cliproxyapi_command_enabled, cliproxyapi_credential_variables, configured_cliproxyapi,
    group_label as provider_group_label, identity as cliproxyapi_scope, register_cliproxyapi,
};
pub(crate) use cliproxyapi::{
    cliproxyapi_fallbacks, context_length as cliproxyapi_context_length,
    resolve_route as resolve_cliproxyapi_route,
};
pub use cliproxyapi::{
    command as run_cliproxyapi_command, endpoint_key as cliproxyapi_endpoint_key,
    management_root as cliproxyapi_management_root, report as cliproxyapi_status,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_groups: Vec<String>,
    /// A separate billing key may list this model only inside a group.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub group_only: bool,
    /// Catalog model kind: `chat`, `decision`, `embedding`, `image`, and so on.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub model_type: Option<String>,
    /// The protocol OpenCode serves natively for this model, when the catalog says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_api: Option<String>,
    /// Provider-advertised route suffixes for this model, e.g. `["/chat/completions","/responses"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_endpoints: Vec<String>,
    /// Per-protocol native endpoints and compatibility notes from the catalog.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub api: BTreeMap<String, ModelApi>,
    /// OpenCode Go plan metadata, when this catalog is the Go gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go: Option<GoModelInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_pdf: Option<bool>,
    /// Whether the catalog lists audio among the model's inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_audio: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_structured_output: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_family: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<String>,
    pub context_length: Option<u64>,
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub supported_parameters: Vec<String>,
    #[serde(default)]
    pub free: bool,
    /// True when catalog pricing explicitly sets both input and output costs to zero.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub advertised_free: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub group_metadata: BTreeMap<String, ModelMetadata>,
}
impl Model {
    pub fn supports(&self, parameter: &str) -> bool {
        self.supported_parameters
            .iter()
            .any(|name| name == parameter)
    }

    pub fn is_chat(&self) -> bool {
        self.model_type.as_deref().is_none_or(|kind| kind == "chat")
    }

    pub fn reasoning_field(&self, protocol: &str) -> Option<&str> {
        self.api
            .get(protocol)
            .and_then(|api| api.compatibility.reasoning_field.as_deref())
    }

    /// The native protocol to prefer for a catalog row that only advertises route suffixes
    /// (`supported_endpoints`). Mirrors Command Code's documented split: Responses for `gpt-*`,
    /// Messages for `claude-*`, Chat Completions otherwise.
    pub(crate) fn derived_api(&self) -> Option<&'static str> {
        derive_supported_api(&self.id, &self.supported_endpoints)
    }

    pub fn for_provider_group(mut self, group: Option<&str>) -> Self {
        if let Some(metadata) = group
            .and_then(|group| self.group_metadata.get(group))
            .cloned()
        {
            metadata.apply(&mut self);
        }
        self
    }
}

/// Choose a native route from a model's advertised endpoint suffixes. Returns Mercury's protocol
/// ids (`chat-completions`, `responses`, `messages`), matching the catalog's `recommended_api`.
fn derive_supported_api(model_id: &str, endpoints: &[String]) -> Option<&'static str> {
    let has = |suffix: &str| endpoints.iter().any(|endpoint| endpoint == suffix);
    let chat = has("/chat/completions");
    let responses = has("/responses");
    let messages = has("/messages");
    let listed = [chat, responses, messages]
        .into_iter()
        .filter(|value| *value)
        .count();
    if listed == 0 {
        return None;
    }
    if listed == 1 {
        return Some(if chat {
            "chat-completions"
        } else if responses {
            "responses"
        } else {
            "messages"
        });
    }
    let id = model_id.to_ascii_lowercase();
    let gpt = id.starts_with("gpt-");
    let claude = id.starts_with("claude-");
    // Messages is preferred over the other routes only for Claude models.
    if messages && claude {
        return Some("messages");
    }
    // Responses is preferred over Chat Completions only for GPT models.
    if responses && gpt {
        return Some("responses");
    }
    if chat {
        return Some("chat-completions");
    }
    if responses {
        return Some("responses");
    }
    Some("messages")
}

/// One entry in a catalog model's `api` map. `base_url` is the native endpoint base;
/// `compatibility.reasoning_field` names the wire field that carries reasoning.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelApi {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub compatibility: ModelCompatibility,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCompatibility {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_field: Option<String>,
}

/// OpenCode Go plan metadata. These are policy facts, not capability claims.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoModelInfo {
    /// Monthly usage weight per Go plan, keyed by plan (`go`, `go-plus`, `go-teams`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub monthly_usage: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub training: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zdr: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limited_regions: Option<bool>,
}

/// The three OpenCode Go usage windows returned by `GET {base}/v1/usage`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GoUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolling: Option<GoUsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<GoUsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly: Option<GoUsageWindow>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GoUsageWindow {
    /// `ok` or `rate-limited`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Whole percent used, 0–100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    /// When the window resets, as ISO 8601.
    #[serde(default, rename = "resetsAt", skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

impl GoUsageWindow {
    pub fn limited(&self) -> bool {
        self.status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("rate-limited"))
    }
}

/// Published model capabilities. An absent field has no claim about support.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelMetadata {
    pub context_length: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_vision: Option<bool>,
    pub supports_pdf: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_audio: Option<bool>,
    pub supports_structured_output: Option<bool>,
    pub supports_tools: Option<bool>,
    pub supports_reasoning: Option<bool>,
    pub reasoning_efforts: Option<Vec<String>>,
    pub model_family: Option<String>,
}

impl From<&Model> for ModelMetadata {
    fn from(model: &Model) -> Self {
        Self {
            context_length: model.context_length,
            max_output_tokens: model.max_output_tokens,
            supports_vision: model.supports_vision,
            supports_pdf: model.supports_pdf,
            supports_audio: model.supports_audio,
            supports_structured_output: model.supports_structured_output,
            supports_tools: model.supports_tools,
            supports_reasoning: model.supports_reasoning.or_else(|| {
                (model.supports("reasoning") || model.supports("reasoning_effort")).then_some(true)
            }),
            reasoning_efforts: (!model.reasoning_efforts.is_empty())
                .then(|| model.reasoning_efforts.clone()),
            model_family: model.model_family.clone(),
        }
    }
}

impl ModelMetadata {
    pub fn merge(&mut self, preferred: Self) {
        self.context_length = preferred.context_length.or(self.context_length);
        self.max_output_tokens = preferred.max_output_tokens.or(self.max_output_tokens);
        self.supports_vision = preferred.supports_vision.or(self.supports_vision);
        self.supports_pdf = preferred.supports_pdf.or(self.supports_pdf);
        self.supports_audio = preferred.supports_audio.or(self.supports_audio);
        self.supports_structured_output = preferred
            .supports_structured_output
            .or(self.supports_structured_output);
        self.supports_tools = preferred.supports_tools.or(self.supports_tools);
        self.supports_reasoning = preferred.supports_reasoning.or(self.supports_reasoning);
        if let Some(efforts) = preferred.reasoning_efforts {
            self.reasoning_efforts = Some(efforts);
        }
        if let Some(family) = preferred.model_family {
            self.model_family = Some(family);
        }
    }

    pub fn efforts(&self) -> &[String] {
        if self.supports_reasoning == Some(false) {
            &[]
        } else {
            self.reasoning_efforts.as_deref().unwrap_or_default()
        }
    }

    pub fn apply(&self, model: &mut Model) {
        model.context_length = self.context_length;
        model.max_output_tokens = self.max_output_tokens;
        model.supports_vision = self.supports_vision;
        model.supports_pdf = self.supports_pdf;
        model.supports_audio = self.supports_audio;
        model.supports_structured_output = self.supports_structured_output;
        model.supports_tools = self.supports_tools;
        model.supports_reasoning = self
            .supports_reasoning
            .or_else(|| (!self.efforts().is_empty()).then_some(true));
        model.model_family.clone_from(&self.model_family);
        model.reasoning_efforts = self.efforts().to_vec();
        if model.supports_reasoning == Some(true) && !model.supports("reasoning_effort") {
            model.supported_parameters.push("reasoning_effort".into());
        } else if model.supports_reasoning != Some(true) {
            model
                .supported_parameters
                .retain(|name| !matches!(name.as_str(), "reasoning" | "reasoning_effort"));
        }
        if model.max_output_tokens.is_some() && !model.supports("max_tokens") {
            model.supported_parameters.push("max_tokens".into());
        }
    }
}

/// The provider-native route chosen for one model: the wire protocol, the catalog's base URL,
/// and the reasoning field/efforts the catalog declares for that protocol. It is persisted with
/// the saved endpoint so sessions created without desktop options still route natively.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRoute {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_field: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<String>,
    /// Route this endpoint's requests only through a zero-data-retention upstream. Command Code
    /// enables ZDR per request via a header, so it is carried with the saved route (not `Config`)
    /// to survive restart and reach a remote gateway. Defaults to true for a new endpoint.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub zdr: bool,
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

impl Default for NativeRoute {
    fn default() -> Self {
        Self {
            protocol: None,
            base_url: None,
            reasoning_field: None,
            reasoning_efforts: Vec::new(),
            zdr: true,
        }
    }
}

impl NativeRoute {
    pub fn is_empty(&self) -> bool {
        self.protocol.is_none()
            && self.base_url.is_none()
            && self.reasoning_field.is_none()
            && self.reasoning_efforts.is_empty()
            && self.zdr
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(protocol) = &self.protocol {
            ensure!(
                !protocol.is_empty()
                    && protocol.len() <= 64
                    && protocol
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric()
                            || matches!(character, '_' | '-')),
                "Unsupported provider protocol"
            );
        }
        if let Some(url) = &self.base_url {
            ensure!(
                !url.chars().any(char::is_control) && url.len() <= 2048,
                "Invalid provider base URL"
            );
        }
        if let Some(field) = &self.reasoning_field {
            ensure!(
                !field.is_empty()
                    && field.len() <= 64
                    && field
                        .chars()
                        .all(|character| character.is_ascii_alphanumeric()
                            || matches!(character, '_' | '-')),
                "Invalid reasoning field"
            );
        }
        ensure!(
            self.reasoning_efforts.len() <= 32,
            "Too many reasoning efforts"
        );
        for effort in &self.reasoning_efforts {
            ensure!(
                [
                    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"
                ]
                .contains(&effort.as_str()),
                "Unsupported reasoning effort"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenerationOptions {
    pub temperature: Option<f64>,
    pub max_output_tokens: Option<u32>,
    pub reasoning_effort: Option<String>,
    /// Optional provider group for a CLIProxyAPI model, carried with queued session settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_group: Option<String>,
    #[serde(default)]
    pub fast: bool,
    #[serde(default)]
    pub reasoning_object: bool,
    #[serde(default)]
    pub max_completion_tokens: bool,
    /// The native protocol chosen for this model (`chat-completions`, `responses`, or
    /// `messages`). Persisted with the model options; `None` falls back to Chat Completions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_protocol: Option<String>,
    /// The catalog's native base URL for the chosen protocol, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_base_url: Option<String>,
    /// The catalog field that carries reasoning text for Chat Completions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_field: Option<String>,
    /// The catalog's supported reasoning efforts for the selected model.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<String>,
    /// Command Code zero-data-retention routing, carried with the native route. Defaults on.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub zdr: bool,
    /// OpenCode Go conversation identity for `x-opencode-session`. Runtime data only: it is
    /// derived per conversation and never serialized with saved options or turn records.
    #[serde(skip)]
    #[doc(hidden)]
    pub session_id: String,
    /// OpenRouter `provider` routing preferences derived from the profile's `provider_routing`
    /// policy. Runtime data only: never serialized or sent to non-OpenRouter endpoints.
    #[serde(skip)]
    #[doc(hidden)]
    pub openrouter_provider: Option<serde_json::Value>,
    /// The profile's choice for attached audio clips. Runtime data only, read per turn.
    #[serde(skip)]
    #[doc(hidden)]
    pub audio_input: crate::settings::AudioInput,
    /// The lifetime this chat's cache marks ask for. Runtime data only, chosen per turn.
    #[serde(skip)]
    #[doc(hidden)]
    pub cache_tier: crate::prompt_cache::Tier,
}
impl Default for GenerationOptions {
    fn default() -> Self {
        Self {
            audio_input: Default::default(),
            temperature: None,
            max_output_tokens: None,
            reasoning_effort: None,
            provider_group: None,
            fast: false,
            reasoning_object: false,
            max_completion_tokens: false,
            api_protocol: None,
            api_base_url: None,
            reasoning_field: None,
            reasoning_efforts: Vec::new(),
            zdr: true,
            session_id: String::new(),
            openrouter_provider: None,
            cache_tier: Default::default(),
        }
    }
}
impl GenerationOptions {
    pub(crate) fn requires_reasoning(&self) -> bool {
        self.reasoning_effort
            .as_deref()
            .is_some_and(|effort| !effort.eq_ignore_ascii_case("none"))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.provider_group
                .as_deref()
                .is_none_or(crate::cliproxyapi::valid_group),
            "Invalid CLIProxyAPI group"
        );
        if let Some(value) = self.temperature {
            ensure!(
                value.is_finite() && (0.0..=2.0).contains(&value),
                "Temperature must be between 0 and 2"
            );
        }
        if let Some(value) = self.max_output_tokens {
            ensure!(
                (1..=1_048_576).contains(&value),
                "Maximum output tokens must be between 1 and 1,048,576"
            );
        }
        if let Some(value) = &self.reasoning_effort {
            ensure!(
                [
                    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"
                ]
                .contains(&value.as_str()),
                "Unsupported reasoning effort"
            );
        }
        self.native_route().validate()
    }

    /// The native route this option set applies to the selected model.
    pub fn native_route(&self) -> NativeRoute {
        NativeRoute {
            protocol: self.api_protocol.clone(),
            base_url: self.api_base_url.clone(),
            reasoning_field: self.reasoning_field.clone(),
            reasoning_efforts: self.reasoning_efforts.clone(),
            zdr: self.zdr,
        }
    }

    /// Replace the native route fields as one unit.
    pub fn set_native_route(&mut self, route: &NativeRoute) {
        self.api_protocol.clone_from(&route.protocol);
        self.api_base_url.clone_from(&route.base_url);
        self.reasoning_field.clone_from(&route.reasoning_field);
        self.reasoning_efforts.clone_from(&route.reasoning_efforts);
        self.zdr = route.zdr;
    }

    /// Fill native route fields that are absent, keeping an explicit per-session choice.
    /// A route for a different protocol never overwrites the session's selected protocol.
    pub fn fill_native_route(&mut self, route: &NativeRoute) {
        if route.is_empty() {
            return;
        }
        // ZDR is an endpoint-wide privacy posture, not a per-protocol one: take it always.
        self.zdr = route.zdr;
        if self.api_protocol.is_none() {
            self.set_native_route(route);
            return;
        }
        if self.api_protocol == route.protocol {
            if self.api_base_url.is_none() {
                self.api_base_url.clone_from(&route.base_url);
            }
            if self.reasoning_field.is_none() {
                self.reasoning_field.clone_from(&route.reasoning_field);
            }
            if self.reasoning_efforts.is_empty() {
                self.reasoning_efforts.clone_from(&route.reasoning_efforts);
            }
        }
    }

    pub(crate) fn apply(&self, body: &mut Value, anthropic: bool) -> Result<()> {
        self.validate()?;
        if self.fast && !anthropic {
            body["service_tier"] = json!("priority");
        }
        if let Some(value) = self.temperature {
            if anthropic {
                ensure!(
                    value <= 1.0,
                    "Anthropic temperature must be between 0 and 1"
                );
            }
            body["temperature"] = json!(value);
        }
        if let Some(value) = self.max_output_tokens {
            body[if !anthropic && self.max_completion_tokens {
                "max_completion_tokens"
            } else {
                "max_tokens"
            }] = json!(value);
        }
        if let Some(value) = &self.reasoning_effort {
            ensure!(
                !anthropic,
                "Native Anthropic reasoning configuration is not supported by this model control"
            );
            let value = if value == "ultra" {
                "max"
            } else {
                value.as_str()
            };
            if self.reasoning_object && value == "none" {
                body["reasoning"] = json!({"enabled":false});
            } else if self.reasoning_object {
                body["reasoning"] = json!({"effort":value});
            } else {
                body["reasoning_effort"] = json!(value);
            }
        }
        Ok(())
    }

    pub(crate) fn apply_responses(&self, body: &mut Value) -> Result<()> {
        self.validate()?;
        if let Some(value) = self.max_output_tokens {
            body["max_output_tokens"] = json!(value);
        }
        if let Some(effort) = &self.reasoning_effort {
            let effort = if effort == "ultra" { "max" } else { effort };
            body["reasoning"] = json!({"effort": effort});
        }
        Ok(())
    }
}

/// The last successful CLIProxyAPI listing for this endpoint and credential.
pub fn cached_catalog(config: &Config) -> Option<Vec<Model>> {
    cliproxyapi::cached_catalog(config)
}

/// GET /models only: selecting or inspecting a model never invokes inference.
pub async fn discover(config: Config) -> Result<Vec<Model>> {
    list_catalog(config, true).await
}

/// Read the OpenCode Go usage meters. This is a plain authenticated GET and never runs
/// inference.
pub async fn opencode_go_usage(config: Config) -> Result<GoUsage> {
    ensure!(
        config.kind.is_opencode_go(),
        "OpenCode Go usage is only available for OpenCode Go"
    );
    let provider = Provider::for_catalog(config)?;
    provider.opencode_go_usage().await
}

const GO_LIMIT_TTL: std::time::Duration = std::time::Duration::from_secs(300);

fn cached_go_limit_is_fresh(at: std::time::Instant, now: std::time::Instant) -> bool {
    now.saturating_duration_since(at) < GO_LIMIT_TTL
}

type CatalogFacts<T> = std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(String, String), (std::time::Instant, Option<T>)>>,
>;

/// One fact about the configured model from its provider's catalog. The lookup is cached
/// briefly so a per-turn check does not add a catalog request to every message.
async fn catalog_fact<T: Copy>(
    facts: &CatalogFacts<T>,
    config: &Config,
    read: impl Fn(Model) -> Option<T>,
) -> Option<T> {
    let key = (config.base_url.clone(), config.model.clone());
    if let Ok(facts) = facts.lock()
        && let Some((at, fact)) = facts.get(&key)
        && cached_go_limit_is_fresh(*at, std::time::Instant::now())
    {
        return *fact;
    }
    let fact = tokio::time::timeout(std::time::Duration::from_secs(2), discover(config.clone()))
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|models| models.into_iter().find(|model| model.id == config.model))
        .and_then(read);
    if let Ok(mut facts) = facts.lock() {
        facts.insert(key, (std::time::Instant::now(), fact));
    }
    fact
}

/// The catalog's `limit.output` for a Go model.
pub(crate) async fn opencode_go_output_limit(config: &Config) -> Option<u64> {
    static LIMITS: CatalogFacts<u64> = std::sync::LazyLock::new(Default::default);
    catalog_fact(&LIMITS, config, |model| model.max_output_tokens).await
}

/// Whether the provider's catalog lists audio among the configured model's inputs. `None` when
/// the catalog does not say.
pub(crate) async fn accepts_audio(config: &Config) -> Option<bool> {
    static AUDIO: CatalogFacts<bool> = std::sync::LazyLock::new(Default::default);
    catalog_fact(&AUDIO, config, |model| model.supports_audio).await
}

/// List available models, observing the CLIProxyAPI catalog TTL unless refreshed explicitly.
pub async fn list_catalog(config: Config, refresh: bool) -> Result<Vec<Model>> {
    let (_, models) = list_catalog_with_endpoint(config, refresh).await?;
    Ok(models)
}

/// List models with the provider base URL resolved before catalog discovery.
pub async fn list_catalog_with_endpoint(
    config: Config,
    refresh: bool,
) -> Result<(String, Vec<Model>)> {
    let config = catalog_config(config, accounts::access_token).await?;
    let endpoint = config.base_url.clone();
    let kind = config.kind;
    let provider = Provider::for_catalog(config)?;
    let models = if kind == ProviderKind::CliProxyApi {
        cliproxyapi::discover(&provider, refresh).await?
    } else {
        discover_catalog(kind, provider.catalog_requests()?, |_, _| None).await?
    };
    Ok((endpoint, models))
}

async fn catalog_config<F, Fut>(config: Config, token: F) -> Result<Config>
where
    F: FnOnce(&'static str) -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    let mut config = config;
    if config.model.trim().is_empty() {
        config.model = "catalog-discovery".into();
    }
    config.validate()?;
    if config.kind == ProviderKind::CliProxyApi {
        return Ok(config);
    }
    accounts::resolve_with(portal::catalog_credentials(config).await?, token).await
}

/// Read a bounded provider catalog using the provider's grouping rule.
pub async fn discover_catalog(
    kind: ProviderKind,
    requests: Vec<reqwest::RequestBuilder>,
    group: impl Fn(&str, Option<&str>) -> Option<String>,
) -> Result<Vec<Model>> {
    for request in requests {
        let models = read_catalog_response(kind, request, &group, false).await?;
        if !models.is_empty() {
            return Ok(models);
        }
    }
    anyhow::bail!("Provider returned an empty model catalog")
}

/// Read one authoritative catalog. A valid listing may contain no models.
pub async fn read_catalog(
    request: reqwest::RequestBuilder,
    group: impl Fn(&str, Option<&str>) -> Option<String>,
) -> Result<Vec<Model>> {
    read_catalog_response(ProviderKind::Auto, request, &group, true).await
}

/// A model-catalog request failed. Discovery is a read-only capability check rather than an
/// inference attempt, so an HTTP 401 from a catalog must never make the inference fallback path
/// treat the selected provider as unavailable and switch models.
#[derive(Debug)]
pub(crate) struct CatalogFailure(anyhow::Error);

impl std::fmt::Display for CatalogFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, formatter)
    }
}

impl std::error::Error for CatalogFailure {}

async fn read_catalog_response(
    kind: ProviderKind,
    request: reqwest::RequestBuilder,
    group: &impl Fn(&str, Option<&str>) -> Option<String>,
    authoritative: bool,
) -> Result<Vec<Model>> {
    let mut models = Vec::new();
    let mut total_bytes = 0;
    let mut seen = HashSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut page = request
            .try_clone()
            .context("Cannot repeat a model catalog request")?;
        if let Some(after) = &cursor {
            page = page.query(&[("after_id", after)]);
        }
        let mut response = page
            .send()
            .await
            .map_err(|_| anyhow!("Could not reach the provider model catalog"))?;
        if !response.status().is_success() {
            // Use the same entitlement mapping as inference so Discover models reports an
            // uncovered key or plan verbatim instead of a generic credential hint.
            return Err(
                CatalogFailure(crate::provider::http_error(response, true, kind).await).into(),
            );
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow!("Model catalog download was interrupted"))?
        {
            ensure!(
                total_bytes + bytes.len() + chunk.len() <= 16 * 1_048_576,
                "Model catalog exceeded the maximum size"
            );
            bytes.extend_from_slice(&chunk);
        }
        let value: Value =
            serde_json::from_slice(&bytes).context("Provider returned an invalid model catalog")?;
        let entries = if authoritative {
            value
                .get("data")
                .or_else(|| value.get("models"))
                .and_then(Value::as_array)
        } else {
            value
                .get("data")
                .and_then(Value::as_array)
                .or_else(|| value.get("models").and_then(Value::as_array))
        }
        .context("Provider returned no model list")?;
        total_bytes += bytes.len();
        let mut entries = catalog_entries(entries, group, authoritative)?;
        if kind.is_commandcode() {
            // The catalog carries no capability block, so advertise reasoning to show the
            // standard effort menu; the per-route wire translation clamps on send.
            for model in &mut entries {
                if model.model_type.is_none() {
                    model.supports_reasoning.get_or_insert(true);
                    if !model
                        .supported_parameters
                        .iter()
                        .any(|p| p == "reasoning_effort")
                    {
                        model.supported_parameters.push("reasoning_effort".into());
                    }
                }
            }
        }
        models.extend(entries);
        ensure!(
            models.len() <= 20_000,
            "Model catalog exceeded the model limit"
        );
        if value["has_more"] != true {
            break;
        }
        let next = value["last_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("Missing model catalog cursor")?;
        ensure!(
            seen.len() < 256 && seen.insert(next.to_owned()),
            "Invalid model catalog pagination"
        );
        cursor = Some(next.to_owned());
    }
    let mut ids = HashSet::new();
    models.retain(|model| ids.insert(model.id.clone()));
    models.sort_by_cached_key(|model| (model.name.to_lowercase(), model.id.clone()));
    Ok(models)
}

fn catalog_entries(
    entries: &[Value],
    group: &impl Fn(&str, Option<&str>) -> Option<String>,
    authoritative: bool,
) -> Result<Vec<Model>> {
    let mut models = Vec::new();
    let mut valid_list = entries.is_empty();
    for entry in entries.iter().take(20_000) {
        let Some(id) = entry
            .get("id")
            .or_else(|| entry.get("slug"))
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty() && id.len() <= 1024)
        else {
            continue;
        };
        valid_list = true;
        if entry
            .get("visibility")
            .and_then(Value::as_str)
            .is_some_and(|value| {
                value.eq_ignore_ascii_case("hide") || value.eq_ignore_ascii_case("hidden")
            })
        {
            continue;
        }
        let provider_groups = group(id, entry["owned_by"].as_str()).into_iter().collect();
        let mut supported_parameters: Vec<String> = entry
            .get("supported_parameters")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|name| name.len() < 128)
            .map(str::to_owned)
            .collect();
        let capabilities = entry.get("capabilities").filter(|value| value.is_object());
        let reasoning = capabilities.and_then(|capabilities| capabilities.get("reasoning"));
        let reasoning_efforts: Vec<String> = reasoning
            .and_then(|reasoning| reasoning.get("effort"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|effort| {
                matches!(
                    *effort,
                    "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
                )
            })
            .map(str::to_owned)
            .collect();
        let supports_reasoning = reasoning
            .and_then(|reasoning| reasoning.get("supported").and_then(Value::as_bool))
            .or_else(|| {
                reasoning
                    .and_then(|reasoning| reasoning.get("toggle").and_then(Value::as_bool))
                    .filter(|toggle| *toggle)
            })
            .or_else(|| (!reasoning_efforts.is_empty()).then_some(true));
        if entry
            .get("supported_reasoning_levels")
            .and_then(Value::as_array)
            .is_some_and(|levels| levels.iter().any(|level| level["effort"].is_string()))
            && !supported_parameters
                .iter()
                .any(|parameter| parameter == "reasoning")
        {
            supported_parameters.push("reasoning".into());
        }
        if supports_reasoning == Some(true)
            && !supported_parameters
                .iter()
                .any(|parameter| matches!(parameter.as_str(), "reasoning" | "reasoning_effort"))
        {
            supported_parameters.push("reasoning_effort".into());
        }
        if capabilities
            .and_then(|capabilities| capabilities.get("temperature"))
            .and_then(Value::as_bool)
            == Some(true)
            && !supported_parameters
                .iter()
                .any(|parameter| parameter == "temperature")
        {
            supported_parameters.push("temperature".into());
        }
        // OpenAI-style catalogs list `modalities.input`; Nous Portal (and OpenRouter) publish
        // `architecture.input_modalities`.
        let inputs = ["/modalities/input", "/architecture/input_modalities"]
            .into_iter()
            .filter_map(|field| entry.pointer(field).and_then(Value::as_array))
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|kind| !kind.trim().is_empty())
                    .collect::<Vec<_>>()
            })
            .find(|values| !values.is_empty())
            .unwrap_or_default();
        let modalities_known = !inputs.is_empty();
        // Catalogs spell these either as a bare family (`image`, `pdf`) or as a MIME type
        // (`image/png`, `application/pdf`). Accept both shapes.
        let supports_vision = modalities_known.then(|| {
            inputs
                .iter()
                .any(|kind| matches!(*kind, "image") || kind.starts_with("image/"))
        });
        let supports_pdf = modalities_known.then(|| {
            inputs
                .iter()
                .any(|kind| matches!(*kind, "pdf" | "application/pdf"))
        });
        let supports_audio = modalities_known.then(|| {
            inputs
                .iter()
                .any(|kind| matches!(*kind, "audio") || kind.starts_with("audio/"))
        });
        let supports_tools = capabilities
            .and_then(|capabilities| capabilities.pointer("/tools/supported"))
            .and_then(Value::as_bool);
        let supports_structured_output = capabilities
            .and_then(|capabilities| capabilities.get("structured_output"))
            .and_then(Value::as_bool);
        let max_output_tokens = entry
            .pointer("/top_provider/max_completion_tokens")
            .or_else(|| entry.get("max_output_tokens"))
            .or_else(|| entry.pointer("/limit/output"))
            .and_then(Value::as_u64);
        if max_output_tokens.is_some()
            && !supported_parameters.iter().any(|parameter| {
                matches!(parameter.as_str(), "max_tokens" | "max_completion_tokens")
            })
        {
            supported_parameters.push("max_tokens".into());
        }
        let api: BTreeMap<String, ModelApi> = entry
            .get("api")
            .and_then(Value::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .map(|(protocol, spec)| {
                        let base_url = spec
                            .get("base_url")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        let reasoning_field = spec
                            .pointer("/compatibility/reasoning_field")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        (
                            protocol.clone(),
                            ModelApi {
                                base_url,
                                compatibility: ModelCompatibility { reasoning_field },
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let go = entry
            .get("go")
            .filter(|value| value.is_object())
            .map(|go| GoModelInfo {
                monthly_usage: go
                    .get("monthly_usage")
                    .and_then(Value::as_object)
                    .map(|usage| {
                        usage
                            .iter()
                            .filter_map(|(plan, value)| {
                                value.as_u64().map(|value| (plan.clone(), value))
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                training: go.get("training").and_then(Value::as_bool),
                zdr: go.get("zdr").and_then(Value::as_bool),
                limited_regions: go.get("limited_regions").and_then(Value::as_bool),
            });
        let zero = |key: &str| {
            entry
                .pointer(&format!("/pricing/{key}"))
                .and_then(|v| {
                    v.as_str()
                        .and_then(|v| v.parse::<f64>().ok())
                        .or_else(|| v.as_f64())
                })
                .is_some_and(|value| value == 0.0)
        };
        // Command Code-style rows advertise only route suffixes, not `recommended_api`.
        let supported_endpoints: Vec<String> = entry
            .get("supported_endpoints")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|endpoint| {
                matches!(*endpoint, "/chat/completions" | "/responses" | "/messages")
            })
            .take(8)
            .map(str::to_owned)
            .collect();
        let recommended_api = entry
            .get("recommended_api")
            .and_then(Value::as_str)
            .filter(|api| api.len() < 64)
            .map(str::to_owned)
            .or_else(|| derive_supported_api(id, &supported_endpoints).map(str::to_owned));
        let advertised_free = zero("prompt") && zero("completion");
        models.push(Model {
            id: id.into(),
            name: entry
                .get("display_name")
                .or_else(|| entry.get("name"))
                .and_then(Value::as_str)
                .filter(|name| name.len() < 2048)
                .unwrap_or(id)
                .into(),
            provider_groups,
            model_type: entry
                .get("type")
                .and_then(Value::as_str)
                .filter(|kind| kind.len() < 64)
                .map(str::to_owned),
            recommended_api,
            supported_endpoints,
            api,
            go,
            supports_vision,
            supports_pdf,
            supports_audio,
            supports_structured_output,
            supports_tools,
            supports_reasoning,
            model_family: entry
                .get("family")
                .and_then(Value::as_str)
                .filter(|family| family.len() < 128)
                .map(str::to_owned),
            reasoning_efforts,
            context_length: entry
                .get("context_length")
                .or_else(|| entry.get("max_input_tokens"))
                .or_else(|| entry.get("context_window"))
                .or_else(|| entry.pointer("/limit/context"))
                .and_then(Value::as_u64),
            max_output_tokens,
            supported_parameters,
            free: advertised_free || id.to_ascii_lowercase().ends_with(":free"),
            advertised_free,
            ..Model::default()
        });
    }
    ensure!(
        !authoritative || valid_list,
        "Provider returned an invalid model list"
    );
    Ok(models)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod opencode_go_catalog_tests;

#[cfg(test)]
mod opencode_go_usage_tests;
