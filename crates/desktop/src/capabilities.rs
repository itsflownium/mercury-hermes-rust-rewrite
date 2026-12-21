//! Capabilities page: port of app/capabilities (Skills · Plugins · Connectors · Tools).
//! The skills catalog is the published snapshot (`docs/api/skills.json`, ~104k rows),
//! decoded off the UI thread on first open. Installing, removing and switching a skill
//! writes the profile's skill library, which the agent reads on its next tool call.
mod skill_cards;
use skill_cards::{clip, fmt_count, skills};
mod plugin_detail;
#[cfg(test)]
use plugin_detail::{ago, plugin_field_placeholder};
use plugin_detail::{display, plugin_detail, review_install_label, update_line};
mod connections;
use connections::{TOOLSETS, can_discover, connectors, toolsets};

use super::{Mercury, Message, ui};
use crate::appearance::text;
use crate::i18n::tr;
use iced::{
    Alignment, Border, Color, ContentFit, Element, Fill, Length, Task,
    widget::{
        Space, button, column, container, image, pick_list, row, rule, stack, text_input, toggler,
    },
};
use mercury_engine::{
    connector,
    settings::ProfileSettings,
    skill_catalog::{self, Entry},
    tools,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod review;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Page {
    #[default]
    Skills,
    Plugins,
    Connectors,
    Toolsets,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Sort {
    #[default]
    Featured,
    Name,
    Installed,
}
impl std::fmt::Display for Sort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Sort::Featured => tr("Featured"),
            Sort::Name => tr("Alphabetical"),
            Sort::Installed => tr("Installed first"),
        })
    }
}

#[derive(Clone)]
pub(super) enum Action {
    Show(Page),
    Search(String),
    Loaded(Result<usize, String>),
    Source(Facet),
    Category(Facet),
    InstalledOnly(bool),
    SortBy(Sort),
    ClearFilters,
    More,
    Hero(isize),
    Open(String),
    CloseDetail,
    Install(String),
    Installed(String, Result<skill_catalog::Status, String>),
    Enable(String, bool),
    Remove(String),
    EnableAll(bool),
    PluginCategory(Facet),
    Toolset(&'static str, bool),
    #[cfg(feature = "warlock")]
    WarlockEnable(bool),
    #[cfg(feature = "warlock")]
    WarlockUseMcp(bool),
    #[cfg(feature = "warlock")]
    WarlockBundle(String),
    #[cfg(feature = "warlock")]
    WarlockSaveBundle,
    #[cfg(feature = "warlock")]
    WarlockManual,
    /// Open the review of a catalog row before installing or updating it.
    PluginReview(String),
    PluginReviewCancel,
    PluginCheckCompatibility,
    PluginCompatibilityChecked(
        uuid::Uuid,
        Result<std::sync::Arc<mercury_engine::plugins::ReviewedCatalogPlugin>, String>,
    ),
    PluginConfirm(uuid::Uuid),
    PluginInstalled(String, Result<String, String>),
    PluginEnable(String, bool),
    PluginRemove(String),
    PluginsInstalledOnly(bool),
    PluginsCheck,
    PluginsChecked(Result<mercury_engine::plugins::updates::Status, String>),
    LaunchPluginsChecked(Result<mercury_engine::plugins::updates::Status, String>),
    PluginOpen(String),
    PluginClose,
    PluginField(String, String),
    PluginClearSecret(String),
    PluginSaveConfig,
    PluginSignIn(String),
    PluginSignedIn(String, Result<usize, String>),
    DiscoverSkills,
    SkillsReady(u64, Result<Value, String>),
    RuntimePlugins(Result<Value, String>),
    Url(String),
    Token(String),
    Save(bool),
    DiscoverTools,
    ToolsReady(u64, Result<Vec<String>, String>),
    Review(review::Action),
}

/// A filter value shown in a pick list; `None` is the "All …" row.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Facet {
    pub value: Option<String>,
    label: String,
    count: Option<usize>,
}
impl std::fmt::Display for Facet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(&self.label))?;
        if let Some(count) = self.count {
            write!(f, " · {count}")?;
        }
        Ok(())
    }
}
fn all(label: &str) -> Facet {
    Facet {
        value: None,
        label: label.into(),
        count: None,
    }
}
fn facet(value: &str, count: usize) -> Facet {
    Facet {
        value: Some(value.into()),
        label: value.into(),
        count: Some(count),
    }
}

const PAGE: usize = 60;
const SHELF: usize = 6;

#[derive(Default)]
pub(super) struct State {
    page: Page,
    search: String,
    loaded: bool,
    loading: bool,
    error: Option<String>,
    notice: Option<String>,
    source: Option<String>,
    category: Option<String>,
    installed_only: bool,
    sort: Sort,
    limit: usize,
    hero: usize,
    status: skill_catalog::Status,
    installing: BTreeSet<String>,
    detail: Option<String>,
    document: Option<String>,
    sources: Vec<Facet>,
    categories: Vec<Facet>,
    plugin_category: Option<String>,
    plugins_installed: Vec<mercury_engine::plugins::Installed>,
    plugin_catalog: Vec<Plugin>,
    plugin_updates: mercury_engine::plugins::updates::Status,
    plugin_checking: bool,
    plugin_busy: BTreeSet<String>,
    plugins_installed_only: bool,
    plugin_pages: Vec<super::plugin_pages::Page>,
    plugin_detail: Option<String>,
    plugin_review: Option<PluginReview>,
    plugin_form: std::collections::BTreeMap<String, String>,
    plugin_clear_secrets: BTreeSet<String>,
    gateway_plugins: Vec<Value>,
    review: review::State,
    #[cfg(feature = "warlock")]
    warlock_bundle: String,
    #[cfg(feature = "warlock")]
    warlock_manual: bool,
    local: Vec<Value>,
    url: String,
    saved_url: String,
    token: String,
    has_token: bool,
    environment: bool,
    tools: Vec<String>,
    busy: bool,
    revision: u64,
}

// ---------------------------------------------------------------- plugins snapshot
/// A catalog row: the bundled catalog, or the newer one fetched at launch or by the daily update.
type Plugin = mercury_engine::plugins::updates::Row;

// ---------------------------------------------------------------- artwork
const ART_FILES: [&str; 4] = [
    "official-art-card-one",
    "official-art-feature",
    "official-art",
    "official-art-card-two",
];
/// `catalog-curation.json` artwork, keyed by `category/name` of the built-in skill.
fn artwork(entry: &Entry) -> Option<image::Handle> {
    // Pre-cropped to the banner's aspect: the renderer does not clip an
    // overflowing `ContentFit::Cover` image to its container.
    static HANDLES: [std::sync::OnceLock<Option<image::Handle>>; 4] =
        [const { std::sync::OnceLock::new() }; 4];
    let key = entry.id.strip_prefix("NousResearch/hermes-agent/skills/")?;
    let index = match key {
        "autonomous-ai-agents/hermes-agent" => 0,
        "autonomous-ai-agents/computer-use" => 1,
        "autonomous-ai-agents/codex" => 2,
        "autonomous-ai-agents/claude-code" => 3,
        _ => return None,
    };
    HANDLES[index]
        .get_or_init(|| {
            let bytes = crate::packaged_art::jpeg("catalog", ART_FILES[index])?;
            crop(&bytes, HERO_ASPECT)
        })
        .clone()
}

const HERO_ASPECT: f32 = 3.6;
fn crop(bytes: &[u8], aspect: f32) -> Option<image::Handle> {
    let decoded = ::image::load_from_memory_with_format(bytes, ::image::ImageFormat::Jpeg).ok()?;
    let (w, h) = (decoded.width(), decoded.height());
    let (cw, ch) = if w as f32 / h as f32 > aspect {
        ((h as f32 * aspect) as u32, h)
    } else {
        (w, (w as f32 / aspect) as u32)
    };
    let rgba = decoded
        .crop_imm((w - cw) / 2, (h - ch) / 2, cw, ch)
        .to_rgba8();
    Some(image::Handle::from_rgba(cw, ch, rgba.into_raw()))
}

// ---------------------------------------------------------------- update
pub(super) fn open(app: &mut Mercury) -> Task<Message> {
    let root = app.library.as_ref().map(|lib| lib.root().to_owned());
    let state = &mut app.capabilities;
    state.detail = None;
    state.document = None;
    state.error = None;
    state.token.clear();
    state.limit = PAGE;
    #[cfg(feature = "warlock")]
    {
        state.warlock_bundle = app
            .profile_settings
            .saved
            .warlock
            .as_ref()
            .and_then(|config| config.bundle.as_ref())
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        state.warlock_manual = false;
    }
    if let Some(root) = &root {
        match skill_catalog::status(root) {
            Ok(status) => state.status = status,
            Err(e) => {
                state.error = Some(crate::tr_format!(
                    "Could not read installed skills: {e:#}",
                    "无法读取已安装的技能。{e:#}",
                    "無法讀取已安裝的技能。{e:#}"
                ))
            }
        }
        match connector::summary(root) {
            Ok(info) => {
                state.has_token = info.has_token;
                state.environment = info.environment;
                state.saved_url.clone_from(&info.url);
                state.url = info.url;
            }
            Err(e) => state.error = Some(e.to_string()),
        }
    }
    let page = state.page;
    let mut tasks = vec![update(app, Action::Show(page))];
    if !app.capabilities.loaded && !app.capabilities.loading {
        app.capabilities.loading = true;
        tasks.push(Task::perform(
            async {
                tokio::task::spawn_blocking(|| skill_catalog::entries().len())
                    .await
                    .map_err(|e| e.to_string())
            },
            |r| Message::Capability(Action::Loaded(r)),
        ));
    }
    Task::batch(tasks)
}

pub(super) fn open_skills(app: &mut Mercury) -> Task<Message> {
    app.capabilities.page = Page::Skills;
    app.update(Message::Navigate(super::Screen::Tools))
}

impl State {
    /// Plugin pages of the enabled plugins: each adds a destination to the global rail.
    pub(super) fn plugin_pages(&self) -> &[super::plugin_pages::Page] {
        &self.plugin_pages
    }
}

fn load_plugins(state: &mut State, root: &std::path::Path) {
    state.plugins_installed = mercury_engine::plugins::installed(root).unwrap_or_default();
    state.plugin_catalog = mercury_engine::plugins::updates::catalog(root);
    state.plugin_updates = mercury_engine::plugins::updates::status(root);
    state.plugin_pages = super::plugin_pages::discover(root, &state.plugins_installed);
}

/// Refresh the plugin catalog and apply plugin updates when the app starts. The gateway does the
/// same when it starts, but it may still be running from an earlier launch.
pub(super) fn at_launch(app: &Mercury) -> Task<Message> {
    let Some(profile) = app.library.clone() else {
        return Task::none();
    };
    if !app.profile_settings.saved.plugin_auto_update {
        return Task::none();
    }
    Task::perform(
        async move {
            mercury_engine::plugins::updates::run(profile)
                .await
                .map_err(|e| format!("{e:#}"))
        },
        |result| pressed(Action::LaunchPluginsChecked(result)),
    )
}

fn reset_paging(state: &mut State) {
    state.limit = PAGE;
    state.detail = None;
    state.document = None;
    state.review.close();
}

fn refresh_runtime_plugins(app: &mut Mercury) -> Task<Message> {
    let Ok(conn) = app.chat_connection() else {
        return Task::none();
    };
    Task::perform(
        async move { conn.request("commands.catalog", json!({})).await },
        |result| Message::Capability(Action::RuntimePlugins(result)),
    )
}

pub(super) fn update(app: &mut Mercury, action: Action) -> Task<Message> {
    let status_conn = if matches!(&action, Action::Show(Page::Plugins)) {
        app.chat_connection().ok()
    } else {
        None
    };
    let root = app.library.as_ref().map(|lib| lib.root().to_owned());
    let review_root = root
        .as_deref()
        .filter(|_| review::local_root(app).is_some());
    let workspace = matches!(action, Action::DiscoverSkills)
        .then(|| app.workspace())
        .flatten();
    let state = &mut app.capabilities;
    match action {
        Action::Show(page) => {
            state.revision = state.revision.wrapping_add(1);
            state.busy = false;
            state.page = page;
            state.error = None;
            state.notice = None;
            reset_paging(state);
            if page == Page::Skills {
                review::refresh(state, review_root);
                return update(app, Action::DiscoverSkills);
            }
            if page == Page::Plugins {
                if let Some(root) = &root {
                    load_plugins(state, root);
                }
                if let Some(conn) = status_conn {
                    return Task::perform(
                        async move { conn.request("commands.catalog", json!({})).await },
                        |r| Message::Capability(Action::RuntimePlugins(r)),
                    );
                }
            }
        }
        Action::RuntimePlugins(result) => match result {
            Ok(value) => {
                state.gateway_plugins = value["plugin_status"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                return super::slash::refresh(app);
            }
            Err(error) => {
                state.error = Some(crate::tr_format!(
                    "Could not refresh plugin status: {error}",
                    "无法刷新插件状态。{error}",
                    "無法重新整理外掛程式狀態。{error}"
                ))
            }
        },
        Action::Search(s) => {
            state.search = s;
            reset_paging(state);
        }
        Action::Loaded(result) => {
            state.loading = false;
            match result {
                Ok(_) => {
                    state.loaded = true;
                    let mut sources = std::collections::BTreeMap::<&str, usize>::new();
                    let mut categories = std::collections::BTreeMap::<&str, usize>::new();
                    for e in skill_catalog::entries() {
                        *sources.entry(&e.source).or_default() += 1;
                        *categories.entry(&e.category).or_default() += 1;
                    }
                    let mut sources: Vec<_> = sources.into_iter().collect();
                    sources.sort_by(|a, b| b.1.cmp(&a.1));
                    let mut categories: Vec<_> = categories.into_iter().collect();
                    categories.sort_by(|a, b| b.1.cmp(&a.1));
                    let official = sources
                        .iter()
                        .filter(|(s, _)| skill_catalog::is_official(s))
                        .map(|(_, n)| n)
                        .sum();
                    state.sources = std::iter::once(all("All sources"))
                        .chain(std::iter::once(facet("Official", official)))
                        .chain(sources.iter().map(|(s, n)| facet(s, *n)))
                        .collect();
                    state.categories = std::iter::once(all("All categories"))
                        .chain(categories.iter().map(|(c, n)| facet(c, *n)))
                        .collect();
                }
                Err(e) => {
                    state.error = Some(crate::tr_format!(
                        "Could not load the skills catalog: {e}",
                        "无法加载技能目录。{e}",
                        "無法載入技能目錄。{e}"
                    ))
                }
            }
        }
        Action::Source(f) => {
            state.source = f.value;
            reset_paging(state);
        }
        Action::Category(f) => {
            state.category = f.value;
            reset_paging(state);
        }
        Action::InstalledOnly(on) => {
            state.installed_only = on;
            reset_paging(state);
        }
        Action::SortBy(sort) => {
            state.sort = sort;
            reset_paging(state);
        }
        Action::ClearFilters => {
            state.source = None;
            state.category = None;
            state.installed_only = false;
            state.search.clear();
            state.sort = Sort::Featured;
            reset_paging(state);
        }
        Action::More => state.limit += PAGE,
        Action::Hero(step) => {
            let n = featured().len().max(1) as isize;
            state.hero = (((state.hero as isize + step) % n + n) % n) as usize;
        }
        Action::Open(id) => {
            state.document = root
                .as_ref()
                .and_then(|root| skill_catalog::document(root, &id).ok().flatten());
            state.detail = Some(id);
        }
        Action::CloseDetail => {
            state.detail = None;
            state.document = None;
        }
        Action::Install(id) => {
            let Some(root) = root else {
                return Task::none();
            };
            if !state.installing.insert(id.clone()) {
                return Task::none();
            }
            state.notice = None;
            state.error = None;
            let key = id.clone();
            return Task::perform(
                async move {
                    skill_catalog::install(&root, &key)
                        .await
                        .map_err(|e| format!("{e:#}"))
                },
                move |r| Message::Capability(Action::Installed(id.clone(), r)),
            );
        }
        Action::Installed(id, result) => {
            state.installing.remove(&id);
            let name = id.rsplit('/').next().unwrap_or(&id).to_owned();
            match result {
                Ok(status) => {
                    state.status = status;
                    state.notice = Some(crate::tr_format!(
                        "Installed {name}. Mercury can use it in your next message.",
                        "已安装 {name}。Mercury 可在下一条消息中使用它。",
                        "已安裝 {name}。Mercury 可在下一則訊息中使用它。"
                    ));
                    if state.detail.as_deref() == Some(id.as_str()) {
                        state.document = root
                            .as_ref()
                            .and_then(|r| skill_catalog::document(r, &id).ok().flatten());
                    }
                }
                Err(e) => {
                    state.error = Some(crate::tr_format!(
                        "Could not install {name}: {e}",
                        "无法安装 {name}。{e}",
                        "無法安裝 {name}。{e}"
                    ))
                }
            }
        }
        Action::Enable(id, on) => {
            let Some(root) = root else {
                return Task::none();
            };
            match skill_catalog::enable(&root, &id, on) {
                Ok(status) => state.status = status,
                Err(e) => state.error = Some(format!("{e:#}")),
            }
        }
        Action::EnableAll(on) => {
            let Some(root) = root else {
                return Task::none();
            };
            let ids: Vec<String> = state
                .status
                .installed
                .iter()
                .filter(|id| state.status.disabled.contains(*id) == on)
                .cloned()
                .collect();
            for id in ids {
                match skill_catalog::enable(&root, &id, on) {
                    Ok(status) => state.status = status,
                    Err(e) => {
                        state.error = Some(format!("{e:#}"));
                        break;
                    }
                }
            }
        }
        Action::Remove(id) => {
            let Some(root) = root else {
                return Task::none();
            };
            match skill_catalog::remove(&root, &id) {
                Ok(status) => {
                    state.status = status;
                    state.document = None;
                }
                Err(e) => state.error = Some(format!("{e:#}")),
            }
        }
        Action::PluginCategory(f) => {
            state.plugin_category = f.value;
            state.limit = PAGE;
        }
        Action::PluginsInstalledOnly(on) => {
            state.plugins_installed_only = on;
            state.limit = PAGE;
        }
        Action::PluginOpen(name) => {
            if let Some(root) = &root {
                let values = mercury_engine::plugins::config(root, &name);
                state.plugin_form = mercury_engine::plugins::config_schema(root, &name)
                    .into_iter()
                    .map(|f| {
                        let v = if f.secret {
                            String::new()
                        } else {
                            values
                                .get(&f.key)
                                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                                .unwrap_or(f.default)
                        };
                        (f.key, v)
                    })
                    .collect();
                state.plugin_clear_secrets.clear();
                state.plugin_detail = Some(name);
                state.error = None;
                state.notice = None;
            }
        }
        Action::PluginClose => {
            state.plugin_detail = None;
            state.plugin_form.clear();
            state.plugin_clear_secrets.clear();
        }
        Action::PluginField(key, value) => {
            if !value.trim().is_empty() {
                state.plugin_clear_secrets.remove(&key);
            }
            state.plugin_form.insert(key, value);
        }
        Action::PluginClearSecret(key) => {
            if !state.plugin_clear_secrets.remove(&key) {
                state.plugin_clear_secrets.insert(key.clone());
                state.plugin_form.insert(key, String::new());
            }
        }
        Action::PluginSaveConfig => {
            if let (Some(library), Some(name)) = (app.library.as_ref(), &state.plugin_detail) {
                match library.save_plugin_config_form(
                    name,
                    &state.plugin_form,
                    &state.plugin_clear_secrets,
                ) {
                    Ok(()) => {
                        for field in mercury_engine::plugins::config_schema(library.root(), name)
                            .into_iter()
                            .filter(|f| f.secret)
                        {
                            state.plugin_form.insert(field.key, String::new());
                        }
                        state.plugin_clear_secrets.clear();
                        state.error = None;
                        state.notice = Some(
                            tr("Plugin settings saved. They apply from the next message.").into(),
                        );
                        return refresh_runtime_plugins(app);
                    }
                    Err(e) => {
                        state.notice = None;
                        state.error = Some(format!("{e:#}"));
                    }
                }
            }
        }
        Action::PluginSignIn(name) => {
            let Some(profile) = app.library.clone() else {
                return Task::none();
            };
            if !state.plugin_busy.insert(name.clone()) {
                return Task::none();
            }
            state.notice = Some(tr("Finish signing in in your browser…").into());
            state.error = None;
            let target = name.clone();
            return Task::perform(
                async move {
                    mercury_engine::plugins::sign_in(&profile, &target, |url: &str| {
                        let _ = super::open_url(url);
                    })
                    .await
                    .map_err(|e| format!("{e:#}"))
                },
                move |r| pressed(Action::PluginSignedIn(name.clone(), r)),
            );
        }
        Action::PluginSignedIn(name, result) => {
            state.plugin_busy.remove(&name);
            match result {
                Ok(n) => {
                    state.notice = Some(crate::tr_format!(
                        "Signed in to {n} server{}.",
                        "已登录 {n} 台服务器{}。",
                        "已登入 {n} 臺伺服器{}。",
                        crate::i18n::plural(n)
                    ));
                    state.error = None;
                }
                Err(e) => {
                    state.notice = None;
                    state.error = Some(e);
                }
            }
        }
        Action::PluginReview(name) => {
            let Some(plugin) = state.plugin_catalog.iter().find(|p| p.name == name) else {
                return Task::none();
            };
            state.plugin_review = Some(PluginReview::new(plugin.clone()));
            state.error = None;
        }
        Action::PluginReviewCancel => state.plugin_review = None,
        Action::PluginCheckCompatibility => {
            let (Some(profile), Some(review)) = (app.library.clone(), state.plugin_review.as_mut())
            else {
                return Task::none();
            };
            if matches!(
                review.check,
                Compatibility::Checking | Compatibility::Checked(Ok(_))
            ) {
                return Task::none();
            }
            review.check = Compatibility::Checking;
            let id = review.id;
            let entry = review.plugin.entry.clone();
            return Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        mercury_engine::plugins::review_catalog_plugin(&profile, &entry)
                            .map(std::sync::Arc::new)
                            .map_err(|error| format!("{error:#}"))
                    })
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()))
                },
                move |result| pressed(Action::PluginCompatibilityChecked(id, result)),
            );
        }
        Action::PluginCompatibilityChecked(id, result) => {
            if let Some(review) = state
                .plugin_review
                .as_mut()
                .filter(|review| review.id == id)
                && matches!(review.check, Compatibility::Checking)
            {
                review.check = Compatibility::Checked(result);
            }
        }
        Action::PluginConfirm(id) => {
            let (Some(profile), Some(review)) = (
                app.library.clone(),
                state
                    .plugin_review
                    .as_ref()
                    .filter(|review| review.id == id),
            ) else {
                return Task::none();
            };
            let name = review.plugin.name.clone();
            if state.plugin_busy.contains(&name) {
                return Task::none();
            }
            // A refresh can change the source, revision or disclosure of the reviewed item.
            state.plugin_catalog = mercury_engine::plugins::updates::catalog(profile.root());
            let plugin = match recheck(&state.plugin_catalog, &review.plugin) {
                Recheck::Reviewed(plugin) => plugin,
                Recheck::Moved(plugin) => {
                    state.plugin_review = Some(PluginReview::new(plugin.clone()));
                    state.error = None;
                    state.notice = Some(crate::tr_format!(
                        "The catalog changed {} while you were reviewing it. Review the current entry before installing.",
                        "审阅期间，目录中的 {} 已更改。请在安装前查看最新内容。",
                        "審閱期間，目錄中的 {} 已更改。請在安裝前查看最新內容。",
                        display(plugin)
                    ));
                    return Task::none();
                }
                Recheck::Withdrawn => {
                    state.plugin_review = None;
                    state.notice = None;
                    state.error = Some(crate::tr_format!(
                        "{name} is no longer offered by the plugin catalog, so nothing was installed.",
                        "插件目录已不再提供 {name}，未安装任何内容。",
                        "外掛程式目錄已不再提供 {name}，未安裝任何內容。"
                    ));
                    return Task::none();
                }
            };
            let Compatibility::Checked(Ok(prepared)) = &review.check else {
                return Task::none();
            };
            let prepared = prepared.clone();
            state.plugin_review = None;
            state.plugin_busy.insert(name.clone());
            state.error = None;
            state.notice = Some(crate::tr_format!(
                "Installing {}…",
                "正在安装 {}…",
                "正在安裝 {}…",
                display(plugin)
            ));
            return Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        prepared
                            .install(&profile)
                            .map(|p| install_notice(&p))
                            .map_err(|e| format!("{e:#}"))
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
                },
                move |result| pressed(Action::PluginInstalled(name.clone(), result)),
            );
        }
        Action::PluginInstalled(name, result) => {
            state.plugin_busy.remove(&name);
            let succeeded = result.is_ok();
            match result {
                Ok(note) => {
                    state.notice = Some(note);
                    state.error = None;
                }
                Err(e) => {
                    state.notice = None;
                    state.error = Some(e);
                }
            }
            if let Some(root) = &root {
                load_plugins(state, root);
            }
            if succeeded {
                return refresh_runtime_plugins(app);
            }
        }
        Action::PluginsCheck => {
            let Some(profile) = app.library.clone() else {
                return Task::none();
            };
            if state.plugin_checking {
                return Task::none();
            }
            state.plugin_checking = true;
            state.error = None;
            state.notice = Some(tr("Checking for plugin updates…").into());
            return Task::perform(
                async move {
                    mercury_engine::plugins::updates::run(profile)
                        .await
                        .map_err(|e| format!("{e:#}"))
                },
                |result| pressed(Action::PluginsChecked(result)),
            );
        }
        Action::PluginsChecked(result) => {
            state.plugin_checking = false;
            match result {
                Ok(status) => {
                    state.notice = Some(
                        mercury_engine::plugins::updates::summary(&status.outcomes)
                            .unwrap_or_else(|| tr("Every installed plugin is up to date.").into()),
                    );
                    let updated = status.outcomes.iter().any(|o| {
                        matches!(o, mercury_engine::plugins::updates::Outcome::Updated { .. })
                    });
                    if let Some(root) = &root {
                        load_plugins(state, root);
                    }
                    if updated {
                        return refresh_runtime_plugins(app);
                    }
                }
                Err(e) => {
                    state.notice = None;
                    state.error = Some(e);
                }
            }
        }
        // A launch refresh speaks only when something changed; a failed fetch keeps the cached catalog.
        Action::LaunchPluginsChecked(result) => {
            let Ok(status) = result else {
                return Task::none();
            };
            if let Some(root) = &root {
                load_plugins(state, root);
            }
            if let Some(line) = mercury_engine::plugins::updates::summary(&status.outcomes) {
                app.note(line);
            }
            if status
                .outcomes
                .iter()
                .any(|o| matches!(o, mercury_engine::plugins::updates::Outcome::Updated { .. }))
            {
                return refresh_runtime_plugins(app);
            }
        }
        Action::PluginEnable(name, on) => {
            if let Some(profile) = &app.library {
                if let Err(e) = mercury_engine::plugins::set_enabled(profile, &name, on) {
                    state.error = Some(format!("{e:#}"));
                }
                load_plugins(state, profile.root());
                return refresh_runtime_plugins(app);
            }
        }
        Action::PluginRemove(name) => {
            let Some(profile) = app.library.clone() else {
                return Task::none();
            };
            if !state.plugin_busy.insert(name.clone()) {
                return Task::none();
            }
            state.error = None;
            state.notice = Some(tr("Removing the plugin…").into());
            let removed = name.clone();
            // Windows may have to wait for the plugin to stop.
            return Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        mercury_engine::plugins::uninstall(&profile, &removed)
                            .map(|()| tr("Plugin removed.").to_owned())
                            .map_err(|e| format!("{e:#}"))
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
                },
                move |result| pressed(Action::PluginInstalled(name.clone(), result)),
            );
        }
        #[cfg(feature = "warlock")]
        Action::WarlockBundle(value) => state.warlock_bundle = value,
        #[cfg(feature = "warlock")]
        Action::WarlockManual => state.warlock_manual = !state.warlock_manual,
        #[cfg(feature = "warlock")]
        Action::WarlockEnable(_) | Action::WarlockUseMcp(_) | Action::WarlockSaveBundle => {
            let Some(profile) = &app.library else {
                return Task::none();
            };
            let update = ProfileSettings::update_warlock(profile, |warlock| match action {
                Action::WarlockEnable(enabled) => warlock.enabled = enabled,
                Action::WarlockUseMcp(use_mcp) => warlock.use_mcp = use_mcp,
                Action::WarlockSaveBundle => {
                    let path = state.warlock_bundle.trim();
                    warlock.bundle = (!path.is_empty()).then(|| std::path::PathBuf::from(path));
                }
                _ => unreachable!("Warlock settings control"),
            });
            match update {
                Ok(saved) => app.profile_settings.saved = saved,
                Err(error) => state.error = Some(error.to_string()),
            }
        }
        Action::Toolset(key, on) => {
            let Some(profile) = &app.library else {
                return Task::none();
            };
            let mut changes = serde_json::Map::new();
            changes.insert(key.into(), json!(on));
            match ProfileSettings::update(profile, &changes) {
                Ok(saved) => app.profile_settings.saved = saved,
                Err(e) => state.error = Some(format!("{e:#}")),
            }
        }
        Action::DiscoverSkills => {
            let Some(path) = workspace else {
                state.local.clear();
                return Task::none();
            };
            state.revision = state.revision.wrapping_add(1);
            let rev = state.revision;
            return Task::perform(
                async move {
                    tokio::task::spawn_blocking(move || {
                        let ctx = tools::Context::new(path)?;
                        tools::invoke("skills_list", &json!({}), &ctx)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())
                },
                move |r| Message::Capability(Action::SkillsReady(rev, r)),
            );
        }
        Action::SkillsReady(rev, result) if rev == state.revision => {
            if let Ok(value) = result {
                state.local = value["skills"].as_array().cloned().unwrap_or_default();
            }
        }
        Action::Url(s) => {
            state.url = s;
            state.tools.clear();
            state.revision = state.revision.wrapping_add(1);
            state.busy = false;
        }
        Action::Token(s) => {
            state.tools.clear();
            state.token = s;
            state.revision = state.revision.wrapping_add(1);
            state.busy = false;
        }
        Action::Save(clear) => {
            let Some(profile) = &app.library else {
                return Task::none();
            };
            let url = if clear { "" } else { &state.url };
            match profile.with_profile_write(|root| connector::save(root, url, &state.token, clear))
            {
                Ok(info) => {
                    state.saved_url.clone_from(&info.url);
                    state.url = info.url;
                    state.token.clear();
                    state.environment = info.environment;
                    state.has_token = info.has_token;
                    state.tools.clear();
                    state.error = None;
                    state.notice = Some(if clear {
                        tr("Disconnected the MCP server.").into()
                    } else {
                        tr("MCP server settings saved.").into()
                    });
                }
                Err(e) => state.error = Some(e.to_string()),
            }
            state.revision = state.revision.wrapping_add(1);
            state.busy = false;
        }
        Action::DiscoverTools => {
            if !can_discover(state) {
                return Task::none();
            }
            let Some(root) = root else {
                return Task::none();
            };
            state.revision = state.revision.wrapping_add(1);
            let rev = state.revision;
            state.busy = true;
            state.error = None;
            return Task::perform(
                async move { connector::discover(&root).await.map_err(|e| e.to_string()) },
                move |r| Message::Capability(Action::ToolsReady(rev, r)),
            );
        }
        Action::Review(action)
            if app.screen == super::Screen::Tools
                && state.page == Page::Skills
                && state.detail.is_none() =>
        {
            return review::update(state, review_root, action);
        }
        Action::ToolsReady(rev, r) if rev == state.revision => {
            state.busy = false;
            match r {
                Ok(tools) => state.tools = tools,
                Err(e) => state.error = Some(e),
            }
        }
        _ => {}
    }
    Task::none()
}

// ---------------------------------------------------------------- queries
fn featured() -> Vec<&'static Entry> {
    let mut picks: Vec<_> = skill_catalog::entries()
        .iter()
        .filter(|e| e.featured > 0)
        .collect();
    picks.sort_by_key(|e| e.featured);
    picks
}
fn installed(state: &State, e: &Entry) -> bool {
    state.status.installed.contains(&e.id)
}
fn enabled(state: &State, e: &Entry) -> bool {
    installed(state, e) && !state.status.disabled.contains(&e.id)
}
fn source_label(source: &str) -> &str {
    match source {
        "built-in" => tr("Built-in"),
        "optional" => tr("Official"),
        other => other,
    }
}

/// Discover view = no search, no facet. Anything else is a flat filtered grid.
fn narrowed(state: &State) -> bool {
    !state.search.trim().is_empty()
        || state.source.is_some()
        || state.category.is_some()
        || state.installed_only
        || state.sort != Sort::Featured
}
fn filtered(state: &State) -> Vec<&'static Entry> {
    let terms: Vec<String> = state
        .search
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let mut rows: Vec<&Entry> = skill_catalog::entries()
        .iter()
        .filter(|e| {
            (match state.source.as_deref() {
                None => true,
                Some("Official") => skill_catalog::is_official(&e.source),
                Some(s) => e.source == s,
            }) && state.category.as_deref().is_none_or(|c| e.category == c)
                && (!state.installed_only || installed(state, e))
                && terms.iter().all(|t| {
                    e.name.to_lowercase().contains(t)
                        || e.description.to_lowercase().contains(t)
                        || e.category.to_lowercase().contains(t)
                        || e.author.to_lowercase().contains(t)
                })
        })
        .collect();
    let rank = |e: &Entry| (e.featured == 0, !skill_catalog::is_official(&e.source));
    match state.sort {
        Sort::Featured => rows.sort_by_key(|e| rank(e)),
        Sort::Name => rows.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        Sort::Installed => rows.sort_by_key(|e| (!installed(state, e), rank(e))),
    }
    rows
}

// ---------------------------------------------------------------- view
fn pressed(action: Action) -> Message {
    Message::Capability(action)
}

pub(super) fn view(app: &Mercury) -> Element<'_, Message> {
    let state = &app.capabilities;
    let p = ui::palette(app.dark);
    let skills_count = state.status.installed.len();
    // The Tools page lists toolsets, so its badge counts the toolsets that are switched on.
    let saved = serde_json::to_value(&app.profile_settings.saved).unwrap_or_default();
    let tools_count = TOOLSETS
        .iter()
        .filter(|(key, _, _)| saved[*key].as_bool().unwrap_or(false))
        .count();
    let pages = [
        (Page::Skills, tr("Skills"), Some(skills_count)),
        (Page::Plugins, tr("Plugins"), None),
        (Page::Connectors, tr("Connectors"), None),
        (Page::Toolsets, tr("Tools"), Some(tools_count)),
    ];
    let mut tabs = row![].spacing(4).align_y(Alignment::Center);
    for (page, name, meta) in pages {
        let active = state.page == page;
        let mut label = row![text(name).size(13).font(ui::medium()).color(if active {
            p.foreground
        } else {
            p.muted
        })]
        .spacing(6)
        .align_y(Alignment::Center);
        if let Some(n) = meta {
            label = label.push(text(n.to_string()).size(11).color(p.muted));
        }
        tabs = tabs.push(
            button(label)
                .padding([5, 11])
                .on_press(pressed(Action::Show(page)))
                .style(move |_, status| button::Style {
                    background: (active || status == button::Status::Hovered)
                        .then_some(p.ink(if active { 0.09 } else { 0.05 }).into()),
                    text_color: p.foreground,
                    border: Border {
                        radius: 6.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
        );
    }
    // PageHeader: the H1 in the display face, then the tab bar under it.
    // The portal's PageTabs: equal-width tabs over a hairline, the brand underline on the open one.
    let tabs: Element<'_, Message> = if app.artwork.is_some() {
        super::portal_shell::page_tabs(
            pages
                .iter()
                .map(|(page, name, meta)| {
                    (
                        *name,
                        meta.map(|n| n.to_string()),
                        Some(pressed(Action::Show(*page))),
                        state.page == *page,
                    )
                })
                .collect(),
            app.dark,
        )
    } else {
        tabs.into()
    };
    let mut body = column![
        text(tr("Capabilities"))
            .size(40)
            .font(crate::appearance::DISPLAY_FONT)
            .line_height(1.1),
        tabs
    ]
    .spacing(20);
    if let Some(err) = &state.error {
        body = body.push(banner(err, p.accent, p));
    }
    if let Some(note) = &state.notice {
        body = body.push(banner(note, p.muted, p));
    }
    body = body.push(match state.page {
        Page::Skills => skills(app),
        Page::Plugins => plugins(app),
        Page::Connectors => connectors(app),
        Page::Toolsets => toolsets(app),
    });
    super::settings::quiet_scroll(container(body).width(Fill).max_width(1080).padding(
        iced::Padding {
            top: 60.0,
            right: 36.0,
            bottom: 32.0,
            left: 36.0,
        },
    ))
    .height(Fill)
    .into()
}

fn banner<'a>(message: &'a str, accent: Color, p: ui::Palette) -> Element<'a, Message> {
    container(text(message).size(12).color(p.foreground))
        .padding([8, 12])
        .width(Fill)
        .style(move |_| {
            ui::panel(
                Color { a: 0.07, ..accent },
                6.0,
                Some(Color { a: 0.25, ..accent }),
            )
        })
        .into()
}

fn search_bar<'a>(
    placeholder: &'a str,
    value: &'a str,
    p: ui::Palette,
    trailing: Element<'a, Message>,
) -> Element<'a, Message> {
    container(
        row![
            ui::icon("search", 14, p.muted),
            text_input(placeholder, value)
                .on_input(|s| pressed(Action::Search(s)))
                .size(14)
                .padding([6, 0])
                .style(move |_, _| text_input::Style {
                    background: Color::TRANSPARENT.into(),
                    border: Border::default(),
                    icon: p.muted,
                    placeholder: p.muted,
                    value: p.foreground,
                    selection: Color {
                        a: 0.25,
                        ..p.accent
                    }
                }),
            trailing
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([4, 12])
    .width(Fill)
    .style(move |_| ui::panel(p.card, 8.0, Some(p.border)))
    .into()
}

struct PluginReview {
    id: uuid::Uuid,
    plugin: Plugin,
    check: Compatibility,
}

impl PluginReview {
    fn new(plugin: Plugin) -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            plugin,
            check: Compatibility::Unchecked,
        }
    }
}

enum Compatibility {
    Unchecked,
    Checking,
    Checked(Result<std::sync::Arc<mercury_engine::plugins::ReviewedCatalogPlugin>, String>),
}

#[derive(Debug, PartialEq)]
enum Recheck<'a> {
    Reviewed(&'a Plugin),
    Moved(&'a Plugin),
    Withdrawn,
}

fn recheck<'a>(catalog: &'a [Plugin], reviewed: &Plugin) -> Recheck<'a> {
    match catalog.iter().find(|plugin| plugin.name == reviewed.name) {
        Some(plugin) if plugin == reviewed => Recheck::Reviewed(plugin),
        Some(plugin) => Recheck::Moved(plugin),
        None => Recheck::Withdrawn,
    }
}

fn plugin_review<'a>(app: &'a Mercury, review: &'a PluginReview) -> Element<'a, Message> {
    let p = ui::palette(app.dark);
    let plugin = &review.plugin;
    let source = if plugin.entry.subdir.is_empty() {
        plugin.entry.repo.clone()
    } else {
        format!("{} · {}", plugin.entry.repo, plugin.entry.subdir)
    };
    let mut body = column![
        text(display(plugin)).size(18).font(ui::medium()),
        text(crate::tr_format!(
            "Revision {}",
            "修订版 {}",
            "修訂版 {}",
            plugin.entry.sha
        ))
        .size(12)
        .color(p.muted),
        text(source).size(12).color(p.muted),
    ]
    .spacing(8);
    if !plugin.platforms.is_empty() {
        body = body.push(
            text(crate::tr_format!(
                "Runs on {}",
                "运行平台：{}",
                "執行平臺：{}",
                plugin.platforms.join(", ")
            ))
            .size(12)
            .color(p.muted),
        );
    }
    body = body.push(
        text(if plugin.description.trim().is_empty() {
            tr("The catalog gives no description for this plugin.").to_owned()
        } else {
            plugin.description.clone()
        })
        .size(13),
    );
    let check = match &review.check {
        Compatibility::Unchecked => button(text(tr("Check compatibility")).size(12))
            .on_press(pressed(Action::PluginCheckCompatibility)),
        Compatibility::Checking => button(text(tr("Checking package…")).size(12)),
        Compatibility::Checked(Err(error)) => {
            body = body.push(text(error).size(12));
            button(text(tr("Check again")).size(12))
                .on_press(pressed(Action::PluginCheckCompatibility))
        }
        Compatibility::Checked(Ok(prepared)) => {
            if let Some(areas) = &prepared.unavailable_desktop_areas {
                body = body.push(
                    text(crate::tr_format!(
                        "Unavailable in Mercury: {areas}",
                        "Mercury 不支持：{areas}",
                        "Mercury 不支援：{areas}"
                    ))
                    .size(12),
                );
            }
            button(text(review_install_label(&app.capabilities, plugin)).size(12))
                .on_press(pressed(Action::PluginConfirm(review.id)))
        }
    };
    body = body.push(
        row![
            check.padding([5, 12]),
            Space::new().width(Fill),
            button(text(tr("Cancel")).size(12))
                .padding([5, 10])
                .style(ui::quiet_button)
                .on_press(pressed(Action::PluginReviewCancel)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    );
    container(body)
        .padding(14)
        .width(Fill)
        .style(move |_| ui::panel(p.card, 8.0, Some(p.border)))
        .into()
}

fn install_notice(p: &mercury_engine::plugins::Installed) -> String {
    let parts = [
        (!p.servers.is_empty()).then(|| {
            crate::tr_format!(
                "{} MCP server{}",
                "{} 台 MCP 服务器{}",
                "{} 臺 MCP 伺服器{}",
                p.servers.len(),
                crate::i18n::plural(p.servers.len())
            )
        }),
        (!p.skills.is_empty()).then(|| {
            crate::tr_format!(
                "{} skill{}",
                "{} 项技能{}",
                "{} 項技能{}",
                p.skills.len(),
                crate::i18n::plural(p.skills.len())
            )
        }),
    ];
    let parts: Vec<String> = parts.into_iter().flatten().collect();
    crate::tr_format!(
        "Installed {} at {}{}",
        "已将 {} 安装到 {}{}",
        "已將 {} 安裝到 {}{}",
        p.title,
        &p.sha[..8],
        if parts.is_empty() {
            String::new()
        } else {
            format!(" · {}", parts.join(" · "))
        }
    )
}

fn plugins(app: &Mercury) -> Element<'_, Message> {
    let state = &app.capabilities;
    let p = ui::palette(app.dark);
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    for plugin in &state.plugin_catalog {
        *counts.entry(&plugin.category).or_default() += 1;
    }
    let stock = mercury_gateway::stock_plugins::has_memory_plugin();
    if stock {
        *counts.entry("Memory").or_default() += 1;
    }
    let options: Vec<Facet> = std::iter::once(all("All categories"))
        .chain(counts.iter().map(|(c, n)| facet(c, *n)))
        .collect();
    let selected = options
        .iter()
        .find(|f| f.value == state.plugin_category)
        .cloned();
    let terms: Vec<String> = state
        .search
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let installed = |name: &str| state.plugins_installed.iter().find(|i| i.name == name);
    let rows: Vec<&Plugin> = state
        .plugin_catalog
        .iter()
        .filter(|plugin| {
            state
                .plugin_category
                .as_deref()
                .is_none_or(|c| plugin.category == c)
                && (!state.plugins_installed_only || installed(&plugin.name).is_some())
                && terms.iter().all(|t| {
                    plugin.name.to_lowercase().contains(t)
                        || plugin.description.to_lowercase().contains(t)
                })
        })
        .collect();
    let show_reliquary = stock
        && state
            .plugin_category
            .as_deref()
            .is_none_or(|category| category == "Memory")
        && terms
            .iter()
            .all(|term| "reliquary stock memory plugin".contains(term));
    let mut col = column![
        search_bar(tr("Search plugins…"), &state.search, p, pick_list(options, selected, |f| pressed(Action::PluginCategory(f))).text_size(12).padding([4, 8]).into()),
        row![text(crate::tr_format!("{} plugins · {} installed · Agent Plugins packages run here; Python plugins run in the built-in Python.", "{} 个插件 · 已安装 {} 个 · Agent Plugins 软件包在此运行，Python 插件使用内置 Python。", "{} 個外掛程式 · 已安裝 {} 個 · Agent Plugins 套件在此執行，Python 外掛程式使用內建 Python。", fmt_count(rows.len() + usize::from(show_reliquary)), rows.iter().filter(|plugin| installed(&plugin.name).is_some()).count() + usize::from(show_reliquary))).size(12).color(p.muted).width(Fill),
            toggler(state.plugins_installed_only).label(tr("Installed only")).text_size(12).size(16).on_toggle(|v| pressed(Action::PluginsInstalledOnly(v)))].align_y(Alignment::Center),
    ].spacing(14);
    col = col.push(update_line(app, p));
    if let Some(error) = &state.error {
        col = col.push(
            text(error.clone())
                .size(12)
                .color(Color::from_rgb8(0xd1, 0x43, 0x43)),
        );
    } else if let Some(notice) = &state.notice {
        col = col.push(text(notice.clone()).size(12).color(p.muted));
    }
    if show_reliquary {
        let details = column![
            text("Reliquary").size(14).font(ui::medium()),
            text(tr(
                "Stock memory plugin for this profile’s General and project memories."
            ))
            .size(12)
            .color(p.muted),
        ]
        .spacing(4)
        .width(Fill);
        col = col.push(
            container(
                row![
                    details,
                    button(text(tr("Configure")).size(12))
                        .style(ui::quiet_button)
                        .on_press(Message::SettingsView(super::settings::View::Memory)),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding(14)
            .style(move |_| ui::panel(p.card, 8.0, None)),
        );
    }
    if !state.gateway_plugins.is_empty() {
        let mut statuses = column![
            text(tr("Plugin runtime status"))
                .size(13)
                .font(ui::medium())
        ]
        .spacing(6);
        for plugin in &state.gateway_plugins {
            let title = plugin["title"]
                .as_str()
                .or(plugin["id"].as_str())
                .unwrap_or(tr("Plugin"));
            let issue = plugin["issue"].as_str();
            let unsupported = plugin["unsupported"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let conflicts = plugin["conflicts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            let detail = issue
                .map(str::to_owned)
                .or_else(|| {
                    (!unsupported.is_empty()).then(|| {
                        crate::tr_format!(
                            "Unsupported: {unsupported}",
                            "不支持：{unsupported}",
                            "不支援：{unsupported}"
                        )
                    })
                })
                .or_else(|| {
                    (!conflicts.is_empty()).then(|| {
                        crate::tr_format!(
                            "Command conflicts: {conflicts}",
                            "命令冲突：{conflicts}",
                            "命令沖突：{conflicts}"
                        )
                    })
                })
                .unwrap_or_else(|| tr("Ready").into());
            statuses = statuses.push(
                row![
                    text(title.to_owned()).size(12).width(180),
                    text(detail).size(12).color(if issue.is_some() {
                        Color::from_rgb8(0xd1, 0x43, 0x43)
                    } else {
                        p.muted
                    })
                ]
                .spacing(10),
            );
            for contribution in plugin["contributions"].as_array().into_iter().flatten() {
                let Some(key) = contribution["key"].as_str() else {
                    continue;
                };
                let boundary = match contribution["activation"].as_str() {
                    Some("now") => tr("Active now"),
                    Some("reload") => tr("Applies on plugin reload"),
                    Some("next_session") => tr("Applies to new chats"),
                    _ => continue,
                };
                let kind = contribution["kind"]
                    .as_str()
                    .unwrap_or("contribution")
                    .replace('_', " ");
                statuses = statuses.push(
                    row![
                        text(format!("{kind} · {key}")).size(11).width(180),
                        text(boundary).size(11).color(p.muted),
                    ]
                    .spacing(10),
                );
            }
        }
        col = col.push(
            container(statuses)
                .padding(14)
                .width(Fill)
                .style(move |_| ui::panel(p.card, 8.0, Some(p.border))),
        );
    }
    if !state.plugin_pages.is_empty() {
        let mut list = column![text(tr("Plugin pages")).size(13).font(ui::medium())].spacing(6);
        for page in &state.plugin_pages {
            list = list.push(
                row![
                    text(page.id.clone()).size(12).width(Fill),
                    button(text(tr("Open")).size(12))
                        .style(ui::quiet_button)
                        .on_press(Message::OpenPluginPage(page.clone()))
                ]
                .align_y(Alignment::Center),
            );
        }
        col = col.push(
            container(list)
                .padding(14)
                .width(Fill)
                .style(move |_| ui::panel(p.card, 8.0, Some(p.border))),
        );
    }
    if let Some(review) = &state.plugin_review {
        col = col.push(plugin_review(app, review));
    }
    if let Some(name) = &state.plugin_detail {
        col = col.push(plugin_detail(app, name));
    }
    let mut grid = column![].spacing(12);
    for chunk in rows.iter().take(state.limit).collect::<Vec<_>>().chunks(3) {
        let mut line = row![].spacing(12);
        for plugin in chunk {
            let busy = state.plugin_busy.contains(&plugin.name);
            let control: Element<'_, Message> = match installed(&plugin.name) {
                Some(record) => row![
                    toggler(record.enabled).size(14).on_toggle({
                        let n = plugin.name.clone();
                        move |v| pressed(Action::PluginEnable(n.clone(), v))
                    }),
                    button(text(tr("Remove")).size(11))
                        .padding([2, 6])
                        .style(ui::quiet_button)
                        .on_press(pressed(Action::PluginRemove(plugin.name.clone()))),
                ]
                .spacing(4)
                .align_y(Alignment::Center)
                .into(),
                None if busy => text(tr("Installing…")).size(11).color(p.muted).into(),
                None if plugin.entry.sha.is_empty() => Space::new().into(),
                None => button(
                    row![
                        ui::icon("add", 11, p.foreground),
                        text(tr("Install")).size(11)
                    ]
                    .spacing(3)
                    .align_y(Alignment::Center),
                )
                .padding([2, 7])
                .style(ui::quiet_button)
                .on_press(pressed(Action::PluginReview(plugin.name.clone())))
                .into(),
            };
            let body = column![
                row![
                    container(text(plugin.category.clone()).size(10).color(p.muted))
                        .padding([2, 6])
                        .style(move |_| ui::panel(p.secondary, 4.0, None)),
                    Space::new().width(Fill),
                    control
                ]
                .align_y(Alignment::Center),
                // Fixed slots keep every card in a row the same height: two lines of title,
                // three of description.
                text(display(plugin))
                    .size(14)
                    .font(ui::medium())
                    .height(Length::Fixed(38.0)),
                text(clip(&plugin.description, 100))
                    .size(12)
                    .color(p.muted)
                    .height(Length::Fixed(48.0)),
            ]
            .spacing(7);
            let open = if installed(&plugin.name).is_some() {
                Some(pressed(Action::PluginOpen(plugin.name.clone())))
            } else {
                (!plugin.url.is_empty()).then(|| Message::Link(plugin.url.clone()))
            };
            line = line.push(
                button(body)
                    .padding(14)
                    .width(Fill)
                    .on_press_maybe(open)
                    .style(move |_, status| button::Style {
                        background: Some(p.card.into()),
                        text_color: p.foreground,
                        border: Border {
                            radius: 10.0.into(),
                            width: 1.0,
                            color: if status == button::Status::Hovered {
                                Color { a: 0.5, ..p.accent }
                            } else {
                                p.border
                            },
                        },
                        ..Default::default()
                    }),
            );
        }
        for _ in chunk.len()..3 {
            line = line.push(Space::new().width(Fill));
        }
        grid = grid.push(line);
    }
    col = col.push(grid);
    if rows.len() > state.limit {
        col = col.push(
            container(
                button(text(tr("More")).size(12))
                    .on_press(pressed(Action::More))
                    .style(ui::quiet_button),
            )
            .center_x(Fill),
        );
    }
    col.into()
}

#[cfg(test)]
mod catalog_tests;

#[cfg(all(test, feature = "warlock"))]
mod warlock_tests;
