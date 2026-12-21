//! Native Scheduled jobs overlay, projected from stock 0284ce17 app/cron.
//! The in-app ticker serves this native profile while Mercury is open. External
//! delivery, blueprints, scripts and monitor jobs remain outside this port.
mod portal;

use crate::ui::{medium, palette, panel};
use crate::{appearance::text, i18n::tr, remote::inbox as remote_inbox};
use chrono::Utc;
use iced::widget::text as text_widget;
use iced::{
    Alignment, Border, Color, Element, Fill, Subscription, Task, Theme,
    widget::{
        Space, button, checkbox, column, container, pick_list, row, scrollable, text_editor,
        text_input,
    },
};
use mercury_engine::{
    Config,
    cron::{self, Draft, InboxItem, Job, Run, Store},
};
pub(super) use remote_inbox::Action as RemoteAction;
use std::{collections::BTreeMap, fmt, path::PathBuf, time::Duration};

#[derive(Clone, Debug)]
pub enum Action {
    Remote(RemoteAction),
    /// Repaint the running timers.
    Redraw,
    Close,
    Refresh,
    Tick,
    Search(String),
    Select(String),
    New,
    Scratch,
    TemplatesClose,
    TemplateSearch(String),
    TemplatePick(usize),
    TemplateSlot(String, String),
    TemplateUse,
    Edit(String),
    EditorClose,
    Save,
    SavePaused,
    Name(String),
    Script(String),
    NoAgent(bool),
    Monitor(String),
    Prompt(text_editor::Action),
    Schedule(String),
    Timezone(String),
    Delivery(String),
    Model(String),
    Frequency(Frequency),
    CatchUp(CatchUp),
    Pause(String),
    Resume(String),
    ActivateLocal(String, u64),
    Trigger(String),
    Triggered(String, String, Result<TriggerResult, String>),
    OpenedRoutine(Result<String, String>),
    OpenRunChat(String),
    Delete(String),
    DeleteCancel,
    DeleteConfirm,
    Stop(String),
    ShowRun(String),
    /// Inbox page: open/close, open an item, follow its run, load the next page.
    InboxView(bool),
    InboxSelect(String),
    InboxRun(String, String),
    InboxMore,
    Opened(u64, Result<Store, String>),
    Loaded(u64, Result<Data, String>),
    Saved(u64, Result<Job, String>),
    Changed(u64, Result<(), String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriggerResult {
    Chat(String),
    Completed { run_id: String },
}
impl TriggerResult {
    pub fn from_reply(reply: &serde_json::Value) -> Result<Self, String> {
        if let Some(id) = reply["session_id"].as_str().filter(|id| !id.is_empty()) {
            return Ok(Self::Chat(id.to_owned()));
        }
        if reply["status"] == "completed"
            && let Some(id) = reply["run_id"].as_str().filter(|id| !id.is_empty())
        {
            return Ok(Self::Completed {
                run_id: id.to_owned(),
            });
        }
        Err(reply["error"]
            .as_str()
            .unwrap_or(tr("Scheduled run could not start"))
            .to_owned())
    }
}
#[derive(Clone, Debug)]
pub struct Data {
    jobs: Vec<Job>,
    runs: BTreeMap<String, Vec<Run>>,
    live: Vec<Run>,
    selected: Option<String>,
    inbox: Vec<InboxItem>,
    inbox_unread: usize,
    inbox_total: usize,
    inbox_next: Option<usize>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frequency {
    Daily,
    Weekdays,
    Weekly,
    Monthly,
    Hourly,
    Every15,
    Custom,
}
impl Frequency {
    const ALL: [Self; 7] = [
        Self::Daily,
        Self::Weekdays,
        Self::Weekly,
        Self::Monthly,
        Self::Hourly,
        Self::Every15,
        Self::Custom,
    ];
    fn expression(self) -> Option<&'static str> {
        match self {
            Self::Daily => Some("0 9 * * *"),
            Self::Weekdays => Some("0 9 * * 1-5"),
            Self::Weekly => Some("0 9 * * 1"),
            Self::Monthly => Some("0 9 1 * *"),
            Self::Hourly => Some("0 * * * *"),
            Self::Every15 => Some("*/15 * * * *"),
            Self::Custom => None,
        }
    }
    fn for_expression(expr: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|frequency| frequency.expression() == Some(expr))
            .unwrap_or(Self::Custom)
    }
}
impl fmt::Display for Frequency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Daily => tr("Daily"),
            Self::Weekdays => tr("Weekdays"),
            Self::Weekly => tr("Weekly"),
            Self::Monthly => tr("Monthly"),
            Self::Hourly => tr("Hourly"),
            Self::Every15 => tr("Every 15 minutes"),
            Self::Custom => tr("Custom"),
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatchUp {
    Default,
    Run,
    Skip,
}
impl fmt::Display for CatchUp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Default => tr("Default"),
            Self::Run => tr("Run once"),
            Self::Skip => tr("Skip"),
        })
    }
}
// Render localized choices while passing the original schedule and enum values.
#[derive(Clone, PartialEq)]
struct Choice(String);
impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(tr(&self.0))
    }
}
struct Editor {
    id: Option<String>,
    /// Names this new routine for Save paused. It is made on the first attempt and kept for
    /// every retry, so a save whose result was lost never creates a second routine.
    draft_key: Option<String>,
    draft: Draft,
    prompt: text_editor::Content,
    frequency: Frequency,
    model: String,
}
pub struct Scheduled {
    pub(super) remote: remote_inbox::Inbox,
    profile: Option<PathBuf>,
    workspace: Option<PathBuf>,
    store: Option<Store>,
    jobs: Vec<Job>,
    runs: BTreeMap<String, Vec<Run>>,
    selected: Option<String>,
    search: String,
    editor: Option<Editor>,
    delete: Option<String>,
    shown_run: Option<String>,
    error: Option<String>,
    loading: bool,
    busy: bool,
    ticking: bool,
    scope: u64,
    request: u64,
    /// Runs claimed or running now. The profile's gateway runs routines; this is its record of them.
    live: Vec<Run>,
    /// Routines gallery: open, and the template being filled with its blanks.
    templates: bool,
    template: Option<(usize, BTreeMap<String, String>)>,
    template_query: String,
    /// The profile Inbox window: results delivered here (newest first), unread and total counts,
    /// the offset of the first result the window does not cover, how many results it should cover
    /// (one page more per request), and whether the Inbox shows in place of Routines.
    inbox: Vec<InboxItem>,
    inbox_unread: usize,
    inbox_total: usize,
    inbox_next: Option<usize>,
    inbox_wanted: usize,
    inbox_open: bool,
    /// The Inbox item whose output is open, by item id.
    inbox_selected: Option<String>,
}
impl Scheduled {
    pub fn new() -> Self {
        Self {
            profile: None,
            workspace: None,
            store: None,
            jobs: vec![],
            runs: BTreeMap::new(),
            selected: None,
            search: String::new(),
            editor: None,
            delete: None,
            shown_run: None,
            error: None,
            loading: false,
            busy: false,
            ticking: false,
            scope: 0,
            request: 0,
            live: vec![],
            templates: false,
            template: None,
            template_query: String::new(),
            inbox: vec![],
            inbox_unread: 0,
            inbox_total: 0,
            inbox_next: None,
            inbox_wanted: cron::INBOX_LIST_LIMIT,
            inbox_open: false,
            inbox_selected: None,
            remote: Default::default(),
        }
    }
    pub fn reset(&mut self, profile: Option<PathBuf>, workspace: Option<PathBuf>) -> Task<Action> {
        self.workspace = workspace;
        if self.profile == profile && self.store.is_some() {
            return Task::none();
        }
        self.scope = self.scope.wrapping_add(1);
        self.request = self.request.wrapping_add(1);
        self.profile = profile.clone();
        self.store = None;
        self.jobs.clear();
        self.runs.clear();
        self.selected = None;
        self.inbox.clear();
        self.inbox_unread = 0;
        self.inbox_total = 0;
        self.inbox_next = None;
        self.inbox_wanted = cron::INBOX_LIST_LIMIT;
        self.inbox_selected = None;
        self.inbox_open = false;
        self.editor = None;
        self.error = None;
        self.busy = false;
        self.ticking = false;
        let Some(profile) = profile else {
            self.loading = false;
            return Task::none();
        };
        self.loading = true;
        let scope = self.scope;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    Store::open_view(&profile).map_err(|error| format!("{error:#}"))
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
            },
            move |result| Action::Opened(scope, result),
        )
    }
    /// Save the open editor. `paused` creates a new routine that waits for an explicit resume,
    /// under the editor's draft key. A key held for more than a day can no longer save once, so
    /// the editor says so and the next save starts a new draft. The store and scope are captured
    /// here, so a profile switch during the save changes only the original profile and cannot
    /// close the new editor.
    fn save(&mut self, paused: bool) -> Task<Action> {
        let (Some(store), Some(editor)) = (self.store.clone(), self.editor.as_mut()) else {
            return Task::none();
        };
        let mut draft = editor.draft.clone();
        draft.prompt = editor.prompt.text();
        draft.model = (!editor.model.trim().is_empty()).then(|| editor.model.trim().to_owned());
        if draft.model.is_none() {
            draft.provider = None;
        }
        let id = editor.id.clone();
        if paused
            && id.is_none()
            && editor
                .draft_key
                .take_if(|key| cron::draft_key_expired(key, Utc::now()))
                .is_some()
        {
            self.error = Some(cron::DraftExpired.to_string());
            return Task::none();
        }
        let draft_key = (paused && id.is_none()).then(|| {
            editor
                .draft_key
                .get_or_insert_with(|| uuid::Uuid::now_v7().to_string())
                .clone()
        });
        draft.paused |= draft_key.is_some();
        let profile = self.profile.clone();
        let scope = self.scope;
        self.busy = true;
        self.error = None;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    super::routines::check_setup(profile.as_deref(), &draft.required_skills)?;
                    match (id, draft_key) {
                        (Some(id), _) => store.update(&id, draft, Utc::now()),
                        (None, Some(key)) => store.create_paused_draft(&key, draft, Utc::now()),
                        (None, None) => store.create(draft, Utc::now()),
                    }
                    .map_err(|error| format!("{error:#}"))
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
            },
            move |result| Action::Saved(scope, result),
        )
    }
    /// Keep an unresolved manual request stable across retries and app restarts.
    pub fn trigger_identity(&self, job: &str) -> Result<String, String> {
        self.pending_trigger(job, None)
    }
    pub fn clear_trigger_identity(&self, job: &str, request: &str) -> Result<(), String> {
        self.pending_trigger(job, Some(request)).map(|_| ())
    }
    pub fn acknowledge_trigger(
        &mut self,
        job: &str,
        request: &str,
        result: Result<TriggerResult, String>,
    ) -> Result<TriggerResult, String> {
        let result = result?;
        self.clear_trigger_identity(job, request)?;
        if let TriggerResult::Completed { run_id } = &result {
            self.selected = Some(job.to_owned());
            self.shown_run = Some(run_id.clone());
            self.editor = None;
            self.delete = None;
            self.templates = false;
            self.error = None;
        }
        Ok(result)
    }
    fn pending_trigger(&self, job: &str, clear: Option<&str>) -> Result<String, String> {
        use fs2::FileExt;
        let root = self
            .profile
            .as_ref()
            .ok_or(tr("No active profile"))?
            .join("cron");
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(".manual-requests.lock"))
            .map_err(|e| e.to_string())?;
        lock.lock_exclusive().map_err(|e| e.to_string())?;
        let path = root.join("manual-requests.json");
        let mut requests: BTreeMap<String, String> = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(error.to_string()),
        };
        let id = if let Some(request) = clear {
            if requests.get(job).is_some_and(|id| id == request) {
                requests.remove(job);
            }
            request.to_owned()
        } else {
            requests
                .entry(job.to_owned())
                .or_insert_with(|| uuid::Uuid::new_v4().to_string())
                .clone()
        };
        let mut temp = tempfile::NamedTempFile::new_in(&root).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&mut temp, &requests).map_err(|e| e.to_string())?;
        temp.as_file().sync_all().map_err(|e| e.to_string())?;
        temp.persist(&path).map_err(|e| e.to_string())?;
        Ok(id)
    }
    pub fn subscription(&self) -> Subscription<Action> {
        if self.store.is_some() {
            let ticks = iced::time::every(Duration::from_secs(15)).map(|_| Action::Tick);
            if self.live.is_empty() {
                ticks
            } else {
                Subscription::batch([
                    ticks,
                    iced::time::every(Duration::from_secs(1)).map(|_| Action::Redraw),
                ])
            }
        } else {
            Subscription::none()
        }
    }
    fn reload(&mut self) -> Task<Action> {
        let Some(store) = self.store.clone() else {
            return Task::none();
        };
        self.request = self.request.wrapping_add(1);
        let request = self.request;
        let selected = self.selected.clone();
        let wanted = self.inbox_wanted.max(cron::INBOX_LIST_LIMIT);
        self.loading = true;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let jobs = store.jobs().map_err(|error| format!("{error:#}"))?;
                    let selected = selected
                        .filter(|id| jobs.iter().any(|job| job.id == *id))
                        .or_else(|| jobs.first().map(|job| job.id.clone()));
                    let history = store.all_runs().map_err(|error| format!("{error:#}"))?;
                    let live = history
                        .iter()
                        .filter(|run| run.status.live())
                        .cloned()
                        .collect();
                    let mut runs: BTreeMap<String, Vec<Run>> = BTreeMap::new();
                    for run in history {
                        runs.entry(run.job_id.clone()).or_default().push(run);
                    }
                    let (mut inbox, mut inbox_unread, mut inbox_total, mut offset) =
                        (Vec::new(), 0, 0, Some(0));
                    while let Some(at) = offset {
                        let page = store
                            .inbox_page(cron::INBOX_LIST_LIMIT, at)
                            .map_err(|error| format!("{error:#}"))?;
                        (inbox_unread, inbox_total) = (page.unread_count, page.total_count);
                        inbox.extend(page.items);
                        offset = page.next_offset.filter(|_| inbox.len() < wanted);
                    }
                    let inbox_next = (inbox.len() < inbox_total).then_some(inbox.len());
                    Ok(Data {
                        jobs,
                        runs,
                        live,
                        selected,
                        inbox,
                        inbox_unread,
                        inbox_total,
                        inbox_next,
                    })
                })
                .await
                .unwrap_or_else(|error| Err(error.to_string()))
            },
            move |result| Action::Loaded(request, result),
        )
    }
    fn mutate(
        &mut self,
        operation: impl FnOnce(Store) -> Result<(), String> + Send + 'static,
    ) -> Task<Action> {
        let Some(store) = self.store.clone() else {
            return Task::none();
        };
        self.busy = true;
        self.error = None;
        let scope = self.scope;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || operation(store))
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()))
            },
            move |result| Action::Changed(scope, result),
        )
    }
    pub fn update(&mut self, action: Action, config: Config) -> Task<Action> {
        if let Some(task) = self.inbox_action(&action) {
            return task;
        }
        match action {
            Action::Refresh => return self.reload(),
            Action::Opened(scope, result) if scope == self.scope => {
                self.loading = false;
                match result {
                    Ok(store) => {
                        self.store = Some(store);
                        return self.reload();
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            Action::Loaded(request, result) if request == self.request => {
                self.loading = false;
                match result {
                    Ok(data) => {
                        self.jobs = data.jobs;
                        self.runs = data.runs;
                        self.live = data.live;
                        self.selected = data.selected;
                        self.inbox = data.inbox;
                        self.inbox_unread = data.inbox_unread;
                        self.inbox_total = data.inbox_total;
                        self.inbox_next = data.inbox_next;
                        self.retain_inbox_selection();
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            Action::Search(search) => self.search = search,
            Action::Select(id) => {
                self.selected = Some(id);
                self.shown_run = None;
                return self.reload();
            }
            Action::New => {
                self.inbox_open = false;
                self.templates = true;
                self.template = None;
                self.error = None;
            }
            Action::TemplateSearch(query) => self.template_query = query,
            Action::TemplatesClose => {
                self.templates = false;
                self.template = None;
                self.template_query.clear();
            }
            Action::TemplatePick(i) => {
                if let Some(t) = super::routines::TEMPLATES.get(i) {
                    self.template = Some((i, super::routines::defaults(t)));
                }
            }
            Action::TemplateSlot(name, value) => {
                if let Some((_, values)) = &mut self.template {
                    values.insert(name, value);
                }
            }
            Action::TemplateUse => {
                let Some((i, values)) = self.template.clone() else {
                    return Task::none();
                };
                let Some(t) = super::routines::TEMPLATES.get(i) else {
                    return Task::none();
                };
                match super::routines::fill(t, &values) {
                    Ok((name, schedule, prompt)) => {
                        let _ = self.update(Action::Scratch, config.clone());
                        if let Some(editor) = &mut self.editor {
                            editor.draft.name = tr(&name).to_owned();
                            editor.draft.schedule = schedule.clone();
                            editor.draft.prompt = prompt.clone();
                            editor.draft.required_skills.clone_from(&t.required_skills);
                            editor.prompt = text_editor::Content::with_text(&prompt);
                            editor.frequency = Frequency::for_expression(&schedule);
                        }
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Action::Scratch => {
                self.templates = false;
                self.template = None;
                let mut draft = Draft {
                    workdir: self.workspace.clone(),
                    ..Draft::default()
                };
                if let Some(profile) = &self.profile
                    && let Ok(settings) = mercury_engine::settings::ProfileSettings::load(profile)
                    && !settings.timezone.is_empty()
                {
                    draft.timezone = settings.timezone;
                }
                self.editor = Some(Editor {
                    id: None,
                    draft_key: None,
                    prompt: text_editor::Content::new(),
                    frequency: Frequency::Daily,
                    model: String::new(),
                    draft,
                });
                self.error = None;
            }
            Action::Edit(id) => {
                if let Some(job) = self.jobs.iter().find(|job| job.id == id) {
                    let draft = job.draft();
                    self.editor = Some(Editor {
                        id: Some(id),
                        draft_key: None,
                        prompt: text_editor::Content::with_text(&draft.prompt),
                        frequency: Frequency::for_expression(&draft.schedule),
                        model: draft.model.clone().unwrap_or_default(),
                        draft,
                    });
                    self.error = None;
                }
            }
            Action::EditorClose if !self.busy => self.editor = None,
            Action::Name(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.name = value;
                }
            }
            Action::Script(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.no_agent &= !value.trim().is_empty();
                    editor.draft.script = value;
                }
            }
            Action::NoAgent(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.no_agent = value;
                }
            }
            Action::Monitor(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.monitor = value;
                }
            }
            Action::Prompt(action) => {
                if let Some(editor) = &mut self.editor {
                    editor.prompt.perform(action);
                }
            }
            Action::Schedule(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.schedule = value;
                    editor.frequency = Frequency::Custom;
                }
            }
            Action::Timezone(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.timezone = value;
                }
            }
            Action::Delivery(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.deliver = value;
                }
            }
            Action::Model(value) => {
                if let Some(editor) = &mut self.editor {
                    editor.model = value;
                }
            }
            Action::Frequency(frequency) => {
                if let Some(editor) = &mut self.editor {
                    editor.frequency = frequency;
                    if let Some(expr) = frequency.expression() {
                        editor.draft.schedule = expr.into();
                    }
                }
            }
            Action::CatchUp(choice) => {
                if let Some(editor) = &mut self.editor {
                    editor.draft.catch_up = match choice {
                        CatchUp::Default => None,
                        CatchUp::Run => Some(true),
                        CatchUp::Skip => Some(false),
                    };
                }
            }
            Action::Save if !self.busy => return self.save(false),
            Action::SavePaused if !self.busy => return self.save(true),
            Action::Saved(scope, result) if scope == self.scope => {
                self.busy = false;
                match result {
                    Ok(job) => {
                        self.editor = None;
                        self.selected = Some(job.id);
                        return self.reload();
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            Action::Pause(id) => {
                return self.mutate(move |store| {
                    store
                        .pause(&id, Utc::now())
                        .map_err(|error| format!("{error:#}"))
                });
            }
            Action::Resume(id) => {
                return self.mutate(move |store| {
                    store
                        .resume(&id, Utc::now())
                        .map_err(|error| format!("{error:#}"))
                });
            }
            Action::ActivateLocal(id, revision) => {
                return self.mutate(move |store| {
                    store
                        .activate_import_locally(&id, revision, Utc::now())
                        .map(|_| ())
                        .map_err(|error| format!("{error:#}"))
                });
            }
            Action::Delete(id) => self.delete = Some(id),
            Action::DeleteCancel => self.delete = None,
            Action::DeleteConfirm => {
                if let Some(id) = self.delete.take() {
                    return self.mutate(move |store| {
                        store.remove(&id).map_err(|error| format!("{error:#}"))
                    });
                }
            }
            Action::Changed(scope, result) if scope == self.scope => {
                self.busy = false;
                match result {
                    Ok(()) => return self.reload(),
                    Err(error) => self.error = Some(error),
                }
            }
            Action::Tick => return self.reload(),
            Action::Trigger(_)
            | Action::Triggered(..)
            | Action::OpenedRoutine(_)
            | Action::OpenRunChat(_) => return Task::none(),
            Action::Stop(id) => {
                if let Some(store) = self.store.clone() {
                    return self
                        .mutate(move |_| store.cancel(&id).map_err(|error| format!("{error:#}")));
                }
            }
            Action::ShowRun(id) => {
                self.shown_run = if self.shown_run.as_ref() == Some(&id) {
                    None
                } else {
                    Some(id)
                }
            }
            _ => {}
        }
        Task::none()
    }
    /// Every job, for the sidebar's Cron jobs section.
    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }
    /// Seconds the job has been running, if a run of it is active.
    pub fn running_for(&self, job: &str) -> Option<u64> {
        self.live
            .iter()
            .filter(|run| run.job_id == job)
            .map(running_seconds)
            .max()
    }
    /// The job's newest live run: seconds running. Its chat shows what it has written.
    pub fn live(&self, job: &str) -> Option<u64> {
        self.live
            .iter()
            .filter(|run| run.job_id == job)
            .map(running_seconds)
            .min()
    }
    fn runs_for(&self, job: &str) -> &[Run] {
        self.runs.get(job).map(Vec::as_slice).unwrap_or_default()
    }
    /// The job's most recent runs, newest first: (run id, when it started).
    pub fn recent_runs(&self, job: &str, limit: usize) -> Vec<(String, String)> {
        let mut runs: Vec<&Run> = self.runs_for(job).iter().collect();
        runs.sort_by(|a, b| b.claimed_at.cmp(&a.claimed_at));
        runs.into_iter()
            .take(limit)
            .map(|r| {
                (
                    r.id.clone(),
                    r.started_at.clone().unwrap_or_else(|| r.claimed_at.clone()),
                )
            })
            .collect()
    }

    /// Routines › New: the curated templates (cron/blueprint_catalog.py), then their blanks.
    fn templates_view(&self) -> Element<'_, Action> {
        use super::routines::TEMPLATES;
        if let Some((i, values)) = &self.template
            && let Some(t) = TEMPLATES.get(*i)
        {
            let mut form = column![
                text(tr(&t.title)).size(15).font(semibold()),
                text(tr(&t.description)).size(12).style(muted)
            ]
            .spacing(10);
            for skill in &t.required_skills {
                form = form.push(text(crate::tr_format!(
                    "Install and enable {skill} in Skills for this profile. Installing a skill grants no account access.",
                    "请在此配置的技能中安装并启用 {skill}。安装技能不会授予账号访问权限。",
                    "請在此設定檔的技能中安裝並啟用 {skill}。安裝技能不會授予帳號存取權限。"
                )).size(12));
            }
            for slot in t.slots.iter().filter(|s| s.name != "deliver") {
                let value = values.get(&slot.name).cloned().unwrap_or_default();
                let name = slot.name.clone();
                let control: Element<'_, Action> =
                    if slot.kind == "enum" && !slot.options.is_empty() {
                        pick_list(
                            slot.options.iter().cloned().map(Choice).collect::<Vec<_>>(),
                            Some(Choice(value)),
                            move |v| Action::TemplateSlot(name.clone(), v.0),
                        )
                        .text_size(12)
                        .padding([5, 8])
                        .into()
                    } else if slot.kind == "weekdays" {
                        pick_list(
                            [
                                "everyday",
                                "weekdays",
                                "weekends",
                                "monday",
                                "tuesday",
                                "wednesday",
                                "thursday",
                                "friday",
                                "saturday",
                                "sunday",
                            ]
                            .map(|day| Choice(day.into()))
                            .to_vec(),
                            Some(Choice(value)),
                            move |v| Action::TemplateSlot(name.clone(), v.0),
                        )
                        .text_size(12)
                        .padding([5, 8])
                        .into()
                    } else {
                        text_input(tr(&slot.default), &value)
                            .on_input(move |v| Action::TemplateSlot(name.clone(), v))
                            .size(12)
                            .padding([6, 8])
                            .width(if slot.kind == "time" { 90.0 } else { 360.0 })
                            .into()
                    };
                let mut label = column![text(tr(&slot.label)).size(12)]
                    .spacing(2)
                    .width(220);
                if !slot.help.is_empty() {
                    label = label.push(text(tr(&slot.help)).size(10).style(muted));
                }
                form = form.push(row![label, control].spacing(14).align_y(Alignment::Center));
            }
            form = form.push(
                row![
                    button(text(tr("Back")).size(12))
                        .on_press(Action::New)
                        .style(quiet),
                    Space::new().width(Fill),
                    button(text(tr("Continue")).size(12))
                        .on_press(Action::TemplateUse)
                        .padding([6, 14])
                ]
                .spacing(8),
            );
            return scrollable(container(form).padding(16).max_width(680))
                .height(Fill)
                .into();
        }
        let mut col = column![
            row![
                text(tr("Start from a template")).size(15).font(semibold()),
                Space::new().width(Fill),
                button(text(tr("Start from scratch")).size(12).style(strong))
                    .on_press(Action::Scratch)
                    .style(quiet),
                button(text(tr("Cancel")).size(12).style(strong))
                    .on_press(Action::TemplatesClose)
                    .style(quiet)
            ]
            .spacing(8)
            .align_y(Alignment::Center)
        ]
        .spacing(10);
        col = col.push(
            text_input(tr("Search templates"), &self.template_query)
                .on_input(Action::TemplateSearch)
                .size(12)
                .padding([7, 10]),
        );
        let groups = super::routines::groups(&TEMPLATES, &self.template_query);
        if groups.is_empty() {
            col = col.push(text(tr("No template matches.")).size(12).style(muted));
        }
        for (category, items) in groups {
            col = col.push(
                text(super::routines::category_label(&category).to_uppercase())
                    .size(10)
                    .font(semibold())
                    .style(muted),
            );
            for chunk in items.chunks(2) {
                let mut line = row![].spacing(10);
                for &i in chunk {
                    let t = &TEMPLATES[i];
                    line = line.push(
                        button(
                            column![
                                text(tr(&t.title)).size(13).font(semibold()).style(strong),
                                text(tr(&t.description)).size(11).style(muted)
                            ]
                            .spacing(4),
                        )
                        .width(Fill)
                        .padding(12)
                        .on_press(Action::TemplatePick(i))
                        .style(move |theme, status| list_row(theme, status, false)),
                    );
                }
                if chunk.len() == 1 {
                    line = line.push(Space::new().width(Fill));
                }
                col = col.push(line);
            }
        }
        // Keep the header's actions and the cards clear of the scrollbar.
        scrollable(container(col).padding(iced::Padding {
            right: 14.0,
            ..iced::Padding::ZERO
        }))
        .height(Fill)
        .into()
    }

    /// Inbox interactions stay out of `update`'s match: each answers the task its store write or
    /// page change needs, and `None` hands the action back to the routines page.
    fn inbox_action(&mut self, action: &Action) -> Option<Task<Action>> {
        match action {
            Action::InboxView(open) => {
                self.inbox_open = *open;
                if !*open {
                    self.inbox_selected = None;
                }
                Some(Task::none())
            }
            Action::InboxMore => {
                self.inbox_wanted = self.inbox_wanted.saturating_add(cron::INBOX_LIST_LIMIT);
                Some(self.reload())
            }
            Action::InboxSelect(id) => {
                self.inbox_open = true;
                self.inbox_selected = Some(id.clone());
                let id = id.clone();
                Some(self.mutate(move |store| {
                    store
                        .set_inbox_read(&id, true, Utc::now())
                        .map(|_| ())
                        .map_err(|error| format!("{error:#}"))
                }))
            }
            Action::InboxRun(job, run)
                if self.delete.is_none()
                    && self.editor.is_none()
                    && self.jobs.iter().any(|known| known.id == *job) =>
            {
                self.inbox_open = false;
                self.inbox_selected = None;
                self.templates = false;
                self.template = None;
                self.template_query.clear();
                self.selected = Some(job.clone());
                self.shown_run = Some(run.clone());
                Some(self.reload())
            }
            _ => None,
        }
    }

    /// Drop a selected Inbox item that a reload no longer carries (read elsewhere or pruned).
    fn retain_inbox_selection(&mut self) {
        if let Some(id) = &self.inbox_selected
            && !self.inbox.iter().any(|item| item.id == *id)
        {
            self.inbox_selected = None;
        }
    }

    /// The Inbox tab's count: unread items only, so a read result does not keep a badge.
    fn unread_badge(&self) -> Option<String> {
        (self.inbox_unread > 0).then(|| self.inbox_unread.to_string())
    }

    /// The open Inbox item's output with the chats and run it belongs to, or the page's empty state.
    fn inbox_stage_body(&self, dark: bool) -> Element<'_, Action> {
        use super::portal_shell::roles;
        let Some(item) = self
            .inbox_selected
            .as_deref()
            .and_then(|id| self.inbox.iter().find(|item| item.id == id))
        else {
            let (title, description) = if self.loading && self.inbox.is_empty() {
                (tr("Loading Inbox..."), "")
            } else if self.inbox.is_empty() {
                (
                    tr("No results yet"),
                    tr("Routines that deliver to the profile Inbox keep their results here."),
                )
            } else {
                (
                    tr("Pick a result"),
                    tr("Its output and the routine that produced it open here."),
                )
            };
            let mut empty = column![
                text(title)
                    .size(18)
                    .font(medium())
                    .color(roles::ink(dark, 0.92))
            ]
            .spacing(8)
            .align_x(Alignment::Center)
            .max_width(380);
            if !description.is_empty() {
                empty = empty.push(
                    text(description)
                        .size(13)
                        .color(roles::ink(dark, 0.55))
                        .align_x(iced::alignment::Horizontal::Center),
                );
            }
            return container(empty)
                .center_x(Fill)
                .center_y(Fill)
                .height(Fill)
                .into();
        };
        let mut actions = row![].spacing(8);
        if let Some(result) = &item.session_id {
            actions = actions.push(portal_text_button(
                "\u{eab6}",
                tr("Open result chat"),
                Some(Action::OpenRunChat(result.clone())),
                true,
                dark,
            ));
        }
        if let Some(source) = &item.routine_session_id {
            actions = actions.push(portal_text_button(
                "\u{eab6}",
                tr("Routine chat"),
                Some(Action::OpenRunChat(source.clone())),
                false,
                dark,
            ));
        }
        if self.delete.is_none()
            && self.editor.is_none()
            && self.jobs.iter().any(|known| known.id == item.job_id)
        {
            actions = actions.push(portal_text_button(
                "\u{eaf2}",
                tr("Show run"),
                Some(Action::InboxRun(item.job_id.clone(), item.run_id.clone())),
                false,
                dark,
            ));
        }
        let head = row![
            text(short(&item.job_name, 60))
                .size(22)
                .font(medium())
                .color(roles::ink(dark, 1.0)),
            text(format!("{} · {}", tr("Delivered"), item.delivered_at))
                .size(12)
                .color(roles::ink(dark, 0.55))
        ]
        .spacing(10);
        scrollable(
            column![
                head,
                actions,
                text(tr("RESULT"))
                    .size(10)
                    .font(super::portal_shell::mono())
                    .color(roles::ink(dark, 0.45)),
                text(&item.output).size(13).color(roles::ink(dark, 0.85))
            ]
            .spacing(10),
        )
        .height(Fill)
        .into()
    }

    /// One Inbox row: its unread dot, the routine's name, when it was delivered and its preview.
    fn inbox_row<'a>(item: &'a InboxItem, selected: bool, dark: bool) -> Element<'a, Action> {
        use super::portal_shell::roles;
        let ink = super::routines::inbox_row_ink(selected, dark);
        let dot = container(Space::new().width(7).height(7))
            .style(move |_| panel(super::routines::inbox_dot(item.unread, dark), 4.0, None));
        let name = text(short(&item.job_name, 32))
            .size(13)
            .color(ink)
            .font(inbox_name_font(item.unread))
            .width(Fill);
        let when = text(short(&item.delivered_at, 16))
            .size(10)
            .font(super::portal_shell::mono())
            .color(roles::ink(dark, 0.45));
        let preview = text(short(&item.preview, 46))
            .size(11)
            .color(roles::ink(dark, 0.5));
        button(
            column![
                row![dot, name, when].spacing(10).align_y(Alignment::Center),
                preview
            ]
            .spacing(3),
        )
        .padding([6, 10])
        .width(Fill)
        .on_press(Action::InboxSelect(item.id.clone()))
        .style(move |_, status| super::routines::inbox_row_style(dark, status, selected))
        .into()
    }

    pub fn view(&self) -> Element<'_, Action> {
        let header = row![
            column![
                text(tr("Routines")).size(14).font(semibold()),
                text(format!(
                    "{} {}",
                    self.jobs.len(),
                    if self.jobs.len() == 1 {
                        "routine"
                    } else {
                        "routines"
                    }
                ))
                .size(12)
                .style(muted)
            ]
            .spacing(3)
            .width(Fill),
            button(
                text("\u{eb37}")
                    .font(iced::Font::with_name("codicon"))
                    .size(15)
            )
            .on_press_maybe((!self.loading).then_some(Action::Refresh))
            .padding([3, 6])
            .style(quiet),
            button(text("×").size(19))
                .on_press(Action::Close)
                .padding([1, 5])
                .style(quiet)
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let mut panel = column![header].spacing(12).height(Fill);
        if let Some(error) = &self.error {
            panel = panel.push(
                container(
                    text(error)
                        .size(12)
                        .style(|theme: &Theme| text_widget::Style {
                            color: Some(theme.palette().danger),
                        }),
                )
                .padding([6, 8]),
            );
        }
        let body: Element<'_, Action> = if let Some(body) = self.overlay_body() {
            body
        } else {
            let search = text_input(tr("Search routines..."), &self.search)
                .on_input(Action::Search)
                .size(12)
                .padding([6, 4]);
            let mut list = column![search].spacing(5);
            let query = self.search.to_lowercase();
            let shown = self.grouped();
            let mut visible = 0;
            let mut last_group = None;
            for (job, group, chip) in shown {
                if last_group != Some(group) {
                    last_group = Some(group);
                    list = list.push(
                        container(text(group.label()).size(9).font(semibold()).style(muted))
                            .padding(iced::Padding {
                                top: 8.0,
                                right: 0.0,
                                bottom: 2.0,
                                left: 6.0,
                            }),
                    );
                }
                visible += 1;
                let selected = self.selected.as_ref() == Some(&job.id);
                let state = job.state.clone();
                let title = short(job.title(), 38);
                let meta = short(job.schedule.display(), 38);
                list = list.push(
                    button(
                        row![
                            text("●")
                                .size(7)
                                .style(move |theme: &Theme| text_widget::Style {
                                    color: Some(state_color(theme, &state))
                                }),
                            column![
                                text(title).size(12),
                                row![
                                    text(meta).size(10).style(muted),
                                    Space::new().width(Fill),
                                    text(tr(chip)).size(9).style(move |theme: &Theme| {
                                        text_widget::Style {
                                            color: Some(match chip {
                                                "Failed" | "Overdue" => theme.palette().danger,
                                                "Paused" => theme.palette().warning,
                                                "Running" | "On" => theme.palette().primary,
                                                _ => Color {
                                                    a: 0.5,
                                                    ..theme.palette().text
                                                },
                                            }),
                                        }
                                    })
                                ]
                            ]
                            .spacing(3)
                        ]
                        .spacing(7)
                        .align_y(Alignment::Center),
                    )
                    .width(Fill)
                    .padding([7, 6])
                    .on_press(Action::Select(job.id.clone()))
                    .style(move |theme, status| list_row(theme, status, selected)),
                );
            }
            list = list.push(
                button(text(tr("+  New routine")).size(12))
                    .on_press_maybe((self.store.is_some() && !self.busy).then_some(Action::New))
                    .width(Fill)
                    .padding([8, 6])
                    .style(quiet),
            );
            let detail = if let Some(job) = self
                .jobs
                .iter()
                .find(|job| self.selected.as_ref() == Some(&job.id))
            {
                self.detail(job, false)
            } else {
                let title = if self.loading {
                    tr("Loading cron jobs...")
                } else if visible == 0 && !query.is_empty() {
                    tr("No matches")
                } else {
                    tr("No scheduled jobs yet")
                };
                container(column![text(title).size(14),text(if query.is_empty(){tr("Schedule a prompt to run on a cron expression. Mercury will run it and deliver results to the destination you pick.")}else{tr("Try a broader search query.")}).size(12).style(muted)].spacing(7).max_width(400)).center_x(Fill).center_y(Fill).padding(24).height(Fill).into()
            };
            row![scrollable(list).width(208).height(Fill), detail]
                .spacing(20)
                .height(Fill)
                .into()
        };
        panel = panel.push(body).push(
            text(tr("Runs while the profile gateway is active · Unattended approval requests are denied"))
                .size(10)
                .style(muted),
        );
        container(panel)
            .padding(20)
            .width(Fill)
            .height(Fill)
            .style(|theme: &Theme| container::Style {
                background: Some(theme.palette().background.into()),
                text_color: Some(theme.palette().text),
                border: Border {
                    radius: 8.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .into()
    }
    /// The routines grouped by state (Needs attention, Scheduled, Paused, Finished) and filtered by
    /// the search, in panel order.
    fn grouped(&self) -> Vec<(&Job, super::routines::Group, &'static str)> {
        let query = self.search.to_lowercase();
        let now = Utc::now();
        let mut shown: Vec<_> = self
            .jobs
            .iter()
            .filter(|job| {
                query.is_empty()
                    || job.title().to_lowercase().contains(&query)
                    || job.prompt.to_lowercase().contains(&query)
            })
            .map(|job| {
                let (group, chip) =
                    super::routines::classify(job, self.running_for(&job.id).is_some(), now);
                (job, group, chip)
            })
            .collect();
        shown.sort_by_key(|(_, group, _)| *group);
        shown
    }

    /// The editor, the template picker or the delete confirmation while one is open: each takes
    /// the detail area in both shells.
    fn overlay_body(&self) -> Option<Element<'_, Action>> {
        if self.templates && self.editor.is_none() {
            return Some(self.templates_view());
        }
        if let Some(editor) = &self.editor {
            return Some(self.editor_view(editor));
        }
        let id = self.delete.as_ref()?;
        let name = self
            .jobs
            .iter()
            .find(|job| job.id == *id)
            .map_or(id.as_str(), |job| job.title());
        Some(
            container(
                column![
                    text(tr("Delete routine?")).size(15).font(semibold()),
                    text(crate::tr_format!(
                        "This will remove {name} permanently. It will stop firing immediately.",
                        "{name} 将被永久移除并立即停止触发。",
                        "{name} 將被永久移除並立即停止觸發。"
                    ))
                    .size(12),
                    row![
                        button(text(tr("Cancel")).size(12))
                            .on_press(Action::DeleteCancel)
                            .style(quiet),
                        button(text(tr("Delete")).size(12))
                            .on_press(Action::DeleteConfirm)
                            .style(button::danger)
                    ]
                    .spacing(8),
                ]
                .spacing(14),
            )
            .padding(20)
            .center_x(Fill)
            .center_y(Fill)
            .height(Fill)
            .into(),
        )
    }

    /// The open routine. In the portal its title, status and actions ride the page header
    /// (`portal_detail_header`), so `portal` leaves them out here.
    fn detail<'a>(&'a self, job: &'a Job, portal: bool) -> Element<'a, Action> {
        let runs = self.runs_for(&job.id);
        let live = runs.iter().find(|run| run.status.live());
        let mut actions = row![
            button(
                text(if job.import_review_pending() {
                    tr("Activate locally")
                } else if job.enabled {
                    tr("Pause")
                } else {
                    tr("Resume")
                })
                .size(12)
            )
            .on_press_maybe((!self.busy).then(|| if job.import_review_pending() {
                Action::ActivateLocal(job.id.clone(), job.definition_revision)
            } else if job.enabled {
                Action::Pause(job.id.clone())
            } else {
                Action::Resume(job.id.clone())
            }))
            .style(quiet),
            button(text(tr("Edit cron")).size(12))
                .on_press_maybe((!self.busy).then(|| Action::Edit(job.id.clone())))
                .style(quiet),
            button(text(tr("Delete")).size(12))
                .on_press_maybe((!self.busy).then(|| Action::Delete(job.id.clone())))
                .style(quiet)
        ]
        .spacing(6);
        actions = if let Some(run) = live {
            actions.push(
                button(text(tr("Stop")).size(12))
                    .on_press(Action::Stop(run.id.clone()))
                    .style(button::danger),
            )
        } else if job.import_review_pending() {
            actions
        } else {
            actions.push(
                button(
                    text(if job.state == "completed" {
                        tr("Run again")
                    } else {
                        tr("Trigger now")
                    })
                    .size(12),
                )
                .on_press_maybe((!self.busy).then(|| Action::Trigger(job.id.clone())))
                .style(quiet),
            )
        };
        let next_label = if job
            .next_run_at
            .as_deref()
            .and_then(|at| cron::instant(at).ok())
            .is_some_and(|at| Utc::now().signed_duration_since(at).num_minutes() > 15)
        {
            tr("Overdue since")
        } else {
            tr("Next")
        };
        let mut detail = column![].spacing(12);
        if !portal {
            detail = detail
                .push(
                    row![
                        text(job.title()).size(16).font(semibold()).width(Fill),
                        text(&job.state)
                            .size(11)
                            .style(move |theme: &Theme| text_widget::Style {
                                color: Some(state_color(theme, &job.state))
                            })
                    ]
                    .spacing(8),
                )
                .push(actions);
        }
        if job.import_review_pending() {
            detail = detail.push(text(crate::tr_format!(
                "Review this imported prompt and its {} schedule. Activate locally uses this profile’s current model and keeps the result here. Choose an approved channel through the gateway for external delivery.",
                "请审阅导入的提示词和按 {} 时区运行的计划。在本机激活后，将使用此配置的当前模型，并把结果保留在这里。如需对外发送，请通过网关选择已批准的频道。",
                "請審閱匯入的提示詞和按 {} 時區執行的排程。在本機啟用後，將使用此設定檔的目前模型，並將結果保留在這裡。若要傳送到外部，請透過閘道選擇已核准的頻道。",
                job.timezone())).size(13));
        }
        let mut detail = detail.extend([
            meta(tr("Frequency"), job.schedule.display()),
            meta(tr("Last"), job.last_run_at.as_deref().unwrap_or("—")),
            meta(next_label, job.next_run_at.as_deref().unwrap_or("—")),
            meta(tr("Deliver to"), delivery_label(&job.deliver)),
            meta(tr("Timezone"), job.timezone()),
            meta(
                tr("Model"),
                job.model.as_deref().unwrap_or(tr("Default (global model)")),
            ),
            text(tr("PROMPT")).size(10).style(muted).into(),
            text(&job.prompt).size(13).into(),
            text(tr("RUN HISTORY")).size(10).style(muted).into(),
        ]);
        if let Some(error) = &job.last_error {
            detail = detail.push(
                text(crate::tr_format!(
                    "Last run failed: {error}",
                    "上次运行失败。{error}",
                    "上次執行失敗。{error}"
                ))
                .size(12)
                .style(|theme: &Theme| text_widget::Style {
                    color: Some(theme.palette().danger),
                }),
            );
        }
        if runs.is_empty() {
            detail = detail.push(text(tr("No runs yet")).size(12).style(muted));
        }
        for run in runs {
            if let Some(id) = &run.gateway_session {
                detail = detail.push(
                    button(text(tr("Open run chat")).size(11))
                        .on_press(Action::OpenRunChat(id.clone()))
                        .style(quiet),
                );
            }
            detail = detail.push(
                button(
                    row![
                        text(format!("{:?}", run.status).to_lowercase()).size(11),
                        text(&run.claimed_at).size(11).style(muted),
                        Space::new().width(Fill),
                        text(if run.manual { "manual" } else { "scheduled" })
                            .size(10)
                            .style(muted)
                    ]
                    .spacing(10),
                )
                .on_press(Action::ShowRun(run.id.clone()))
                .padding([6, 4])
                .width(Fill)
                .style(quiet),
            );
            if self.shown_run.as_ref() == Some(&run.id) {
                if let Some(error) = &run.error {
                    detail = detail.push(text(error).size(12));
                }
                if !run.output.is_empty() {
                    detail = detail.push(text(&run.output).size(12));
                }
            }
        }
        scrollable(detail).width(Fill).height(Fill).into()
    }
    fn editor_view<'a>(&'a self, editor: &'a Editor) -> Element<'a, Action> {
        let label = if editor.id.is_some() {
            tr("Edit cron job")
        } else {
            tr("New cron job")
        };
        let catch_up = match editor.draft.catch_up {
            None => CatchUp::Default,
            Some(true) => CatchUp::Run,
            Some(false) => CatchUp::Skip,
        };
        let local = delivery_label("local");
        let inbox = delivery_label("inbox");
        let mut destinations = vec![local, inbox];
        if let Some(job) = self
            .jobs
            .iter()
            .find(|job| editor.id.as_ref() == Some(&job.id))
            && job.deliver.starts_with("channel:")
        {
            destinations.push(job.deliver.as_str());
        }
        let mut fields=column![text(label).size(15).font(semibold()),text(if editor.id.is_some(){tr("Update the schedule, prompt, or delivery target. Changes apply on next run.")}else{tr("Schedule a prompt to run automatically. Use cron syntax or a natural phrase like every 15 minutes.")}).size(12).style(muted),
            text(tr("Name")).size(12),text_input(tr("Morning briefing"),&editor.draft.name).on_input(Action::Name).size(12).padding(8),
            text(tr("Prompt")).size(12),text_editor(&editor.prompt).on_action(Action::Prompt).height(120).padding(8),
            text(tr("Frequency")).size(12),pick_list(Frequency::ALL,Some(editor.frequency),Action::Frequency).text_size(12).padding(8),
        ].spacing(9).max_width(600);
        if editor.frequency == Frequency::Custom {
            fields = fields
                .push(text(tr("Custom schedule")).size(12))
                .push(
                    text_input(tr("0 9 * * * or weekdays at 9am"), &editor.draft.schedule)
                        .on_input(Action::Schedule)
                        .size(12)
                        .padding(8),
                )
                .push(
                    text(tr(
                        "Cron expression, or phrases like every hour or weekdays at 9am.",
                    ))
                    .size(11)
                    .style(muted),
                );
        }
        fields = fields
            .push(text(tr("Timezone")).size(12))
            .push(
                text_input(tr("UTC or Australia/Sydney"), &editor.draft.timezone)
                    .on_input(Action::Timezone)
                    .size(12)
                    .padding(8),
            )
            .push(text(tr("Deliver to")).size(12))
            .push(
                pick_list(destinations, Some(delivery_label(&editor.draft.deliver)), move |target| {
                    Action::Delivery(delivery_target(target, local, inbox).to_owned())
                })
                .text_size(12)
                .padding(8),
            )
            .push(text(tr("Model")).size(12))
            .push(
                text_input(tr("Default (global model)"), &editor.model)
                    .on_input(Action::Model)
                    .size(12)
                    .padding(8),
            )
            .push(text(tr("Script (optional)")).size(12))
            .push(text_input("collect.py", &editor.draft.script).on_input(Action::Script).size(12).padding(8))
            .push(text(tr("A .py or .sh file in this profile’s scripts folder. Its output is added to the prompt.")).size(11).style(muted))
            .push(checkbox(editor.draft.no_agent).label(tr("Run only the script, without the agent"))
                .on_toggle_maybe((!editor.draft.script.trim().is_empty()).then_some(Action::NoAgent)).size(14).text_size(12))
            .push(text(tr("Run only when this changes (optional)")).size(12))
            .push(text_input(tr("https://example.com/status or check.sh"), &editor.draft.monitor).on_input(Action::Monitor).size(12).padding(8))
            .push(text(tr("If a run is missed")).size(12))
            .push(
                pick_list(
                    [CatchUp::Default, CatchUp::Run, CatchUp::Skip],
                    Some(catch_up),
                    Action::CatchUp,
                )
                .text_size(12)
                .padding(8),
            )
            .push(
                row![
                    Space::new().width(Fill),
                    button(text(tr("Cancel")).size(12))
                        .on_press_maybe((!self.busy).then_some(Action::EditorClose))
                        .style(quiet),
                    // A new routine can be saved without scheduling it: it waits for Resume.
                    editor.id.is_none().then(|| {
                        button(text(tr("Save paused")).size(12))
                            .on_press_maybe((!self.busy).then_some(Action::SavePaused))
                            .style(quiet)
                    }),
                    button(
                        text(if self.busy {
                            "Saving..."
                        } else if editor.id.is_some() {
                            tr("Save changes")
                        } else {
                            tr("Create cron")
                        })
                        .size(12)
                    )
                    .on_press_maybe((!self.busy).then_some(Action::Save))
                ]
                .spacing(8),
            );
        scrollable(
            container(fields)
                .width(Fill)
                .center_x(Fill)
                .padding([4, 16]),
        )
        .height(Fill)
        .into()
    }
}
/// Seconds since a live run started, or since it was claimed if it has not started yet.
fn running_seconds(run: &Run) -> u64 {
    run.started_at
        .as_deref()
        .unwrap_or(&run.claimed_at)
        .parse::<chrono::DateTime<Utc>>()
        .map_or(0, |at| {
            u64::try_from(Utc::now().signed_duration_since(at).num_seconds()).unwrap_or(0)
        })
}
fn semibold() -> iced::Font {
    iced::Font {
        weight: iced::font::Weight::Semibold,
        ..Default::default()
    }
}
fn short(value: &str, max: usize) -> String {
    let mut result: String = value.chars().take(max).collect();
    if value.chars().count() > max {
        result.push('…');
    }
    result
}
/// Full-ink text from the same palette as `muted`, so a title never reads lighter than its description.
fn strong(theme: &Theme) -> text_widget::Style {
    text_widget::Style {
        color: Some(palette(theme.palette().background.r < 0.5).foreground),
    }
}
fn muted(theme: &Theme) -> text_widget::Style {
    text_widget::Style {
        color: Some(palette(theme.palette().background.r < 0.5).muted),
    }
}
fn state_color(theme: &Theme, state: &str) -> Color {
    match state {
        "paused" => theme.palette().warning,
        "error" => theme.palette().danger,
        "running" | "scheduled" | "enabled" => theme.palette().primary,
        _ => Color {
            a: 0.36,
            ..theme.palette().text
        },
    }
}
fn quiet(theme: &Theme, status: button::Status) -> button::Style {
    list_row(theme, status, false)
}
fn list_row(theme: &Theme, status: button::Status, selected: bool) -> button::Style {
    button::Style {
        background: if selected {
            Some(
                Color {
                    a: 0.10,
                    ..theme.palette().primary
                }
                .into(),
            )
        } else if matches!(status, button::Status::Hovered | button::Status::Pressed) {
            Some(
                Color {
                    a: 0.04,
                    ..theme.palette().text
                }
                .into(),
            )
        } else {
            None
        },
        text_color: Color {
            a: if status == button::Status::Disabled {
                0.36
            } else {
                0.85
            },
            ..theme.palette().text
        },
        ..Default::default()
    }
}
fn meta<'a>(label: &'a str, value: &'a str) -> Element<'a, Action> {
    row![
        text(label).size(12).style(muted).width(100),
        text(value).size(12)
    ]
    .spacing(8)
    .into()
}

fn delivery_label(deliver: &str) -> &str {
    match deliver {
        "" | "local" => tr("This desktop"),
        "inbox" => tr("Profile Inbox"),
        route => route,
    }
}

/// The delivery route a picker label names: the two fixed choices by their label, a channel as is.
fn delivery_target<'a>(label: &'a str, local: &str, inbox: &str) -> &'a str {
    if label == local {
        "local"
    } else if label == inbox {
        "inbox"
    } else {
        label
    }
}

/// An unread Inbox row names its routine in the medium weight; a read one uses the regular face.
fn inbox_name_font(unread: bool) -> iced::Font {
    if unread {
        medium()
    } else {
        iced::Font::default()
    }
}

#[cfg(test)]
mod import_controls;

#[cfg(test)]
mod trigger_tests;

#[cfg(test)]
mod delivery_tests {
    use super::*;
    #[test]
    fn delivery_labels_identify_the_route_saved_with_the_job() {
        assert_eq!(delivery_label("local"), "This desktop");
        assert_eq!(delivery_label("inbox"), "Profile Inbox");
        assert_eq!(delivery_label("channel:work"), "channel:work");
        assert_eq!(
            delivery_target("This desktop", "This desktop", "Profile Inbox"),
            "local"
        );
        assert_eq!(
            delivery_target("Profile Inbox", "This desktop", "Profile Inbox"),
            "inbox"
        );
        assert_eq!(
            delivery_target("channel:work", "This desktop", "Profile Inbox"),
            "channel:work"
        );
        assert_ne!(inbox_name_font(true), iced::Font::default());
        assert_eq!(inbox_name_font(false), iced::Font::default());
    }
}

/// The redesign shows the panel's search once a list this long needs it.
const PORTAL_SEARCH_FROM: usize = 9;

/// Whether `group` is the first group the panel lists (it needs no space above its caption).
fn list_is_first(
    group: super::routines::Group,
    shown: &[(&Job, super::routines::Group, &'static str)],
) -> bool {
    shown.first().is_some_and(|(_, first, _)| *first == group)
}

/// A status chip's tone (routine-model.ts STATUS_TONE): on is good, failed is bad, overdue and
/// undelivered warn, running wears the brand, paused and finished stay muted.
fn tone(chip: &str, dark: bool) -> Color {
    use super::portal_shell::roles;
    match chip {
        "On" => roles::online(dark),
        "Failed" => roles::danger(dark),
        "Overdue" | "Not delivered" => roles::pending(dark),
        "Running" => super::shell_art::accent().ink(dark),
        _ => roles::ink(dark, 0.42),
    }
}

/// A 32px secondary icon button (the redesign's size="icon" variant="secondary").
fn portal_icon_button<'a>(
    glyph: &'static str,
    action: Option<Action>,
    dark: bool,
) -> Element<'a, Action> {
    use super::portal_shell::roles;
    button(
        container(
            text(glyph)
                .font(iced::Font::with_name("codicon"))
                .size(15)
                .color(roles::ink(dark, 0.7)),
        )
        .center_x(32)
        .center_y(32),
    )
    .width(32)
    .height(32)
    .padding(0)
    .on_press_maybe(action)
    .style(move |_, status| button::Style {
        background: Some(
            roles::ink(
                dark,
                if matches!(status, button::Status::Hovered) {
                    0.10
                } else {
                    0.05
                },
            )
            .into(),
        ),
        border: Border {
            radius: 3.0.into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .into()
}

/// A labelled header button; `primary` takes the brand fill, as Run now does.
fn portal_text_button<'a>(
    glyph: &'static str,
    label: &'a str,
    action: Option<Action>,
    primary: bool,
    dark: bool,
) -> Element<'a, Action> {
    use super::portal_shell::roles;
    let fill = super::shell_art::accent().fill();
    button(
        container(
            row![
                text(glyph).font(iced::Font::with_name("codicon")).size(14),
                text(label).size(13).font(medium())
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .center_y(Fill),
    )
    .height(32)
    .padding([0, 12])
    .on_press_maybe(action)
    .style(move |_, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let background = if primary {
            if hovered {
                roles::over(dark, fill, 0.85)
            } else {
                fill
            }
        } else {
            roles::ink(dark, if hovered { 0.10 } else { 0.05 })
        };
        button::Style {
            background: Some(background.into()),
            text_color: if primary {
                Color::WHITE
            } else {
                roles::ink(dark, 1.0)
            },
            border: Border {
                radius: 3.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
    .into()
}
