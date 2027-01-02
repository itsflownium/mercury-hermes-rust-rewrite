//! Check, download and run a local model from the Custom Endpoints page.
use super::{Mercury, Message, models, tr, ui};
use iced::{
    Alignment, Element, Fill, Subscription, Task,
    widget::{Space, button, column, progress_bar, row, text},
};
use mercury_turbofit_plugin::{
    local::{self, Offer},
    server::Status,
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{oneshot, watch};

#[derive(Debug, Clone)]
pub(super) enum Action {
    Check,
    Checked(Result<Offer, String>),
    Download,
    /// Stops the download and keeps what arrived, so the next one continues from there.
    Pause,
    Downloaded(Result<Offer, String>),
    Start,
    Stop,
    Ended(Result<(), String>),
    /// Save the running model as the provider for chats.
    Use,
    /// Redraw while progress or the model's status can change.
    Tick,
}

#[derive(Default)]
pub(super) struct State {
    offer: Option<Offer>,
    checking: bool,
    download: Option<Download>,
    server: Option<Server>,
    error: Option<String>,
}

struct Download {
    task: iced::task::Handle,
    done: Arc<AtomicU64>,
}

struct Server {
    /// Taken when the model is asked to stop.
    stop: Option<oneshot::Sender<()>>,
    seen: watch::Receiver<Status>,
}

impl State {
    pub fn subscription(&self) -> Subscription<Action> {
        if self.download.is_some() || self.server.is_some() {
            iced::time::every(Duration::from_millis(500)).map(|_| Action::Tick)
        } else {
            Subscription::none()
        }
    }

    fn update(&mut self, action: Action, folder: Result<PathBuf, String>) -> Task<Action> {
        let folder = match folder {
            Ok(folder) => folder,
            Err(error) => {
                self.error = Some(error);
                return Task::none();
            }
        };
        match action {
            Action::Check if !self.checking => {
                (self.checking, self.error) = (true, None);
                return Task::perform(async { local::check(folder).await.map_err(describe) }, Action::Checked);
            }
            Action::Checked(result) => {
                self.checking = false;
                self.show(result);
            }
            Action::Download if self.download.is_none() && self.server.is_none() => {
                self.error = None;
                let done = Arc::new(AtomicU64::new(0));
                let shown = done.clone();
                let fetch = async move {
                    local::fetch(folder, move |bytes| shown.store(bytes, Ordering::Relaxed)).await.map_err(describe)
                };
                let (task, handle) = Task::perform(fetch, Action::Downloaded).abortable();
                self.download = Some(Download { task: handle, done });
                return task;
            }
            Action::Pause => {
                if let Some(download) = self.download.take() {
                    download.task.abort();
                }
            }
            Action::Downloaded(result) => {
                self.download = None;
                self.show(result);
            }
            Action::Start if self.server.is_none() && self.download.is_none() => {
                self.error = None;
                let (status, seen) = watch::channel(Status::Loading);
                let (stop, stopped) = oneshot::channel::<()>();
                self.server = Some(Server { stop: Some(stop), seen });
                let run = async move {
                    let stopped = async {
                        // Closing the app drops the sender, which also counts as a stop.
                        let _ = stopped.await;
                    };
                    local::serve(folder, status, stopped).await.map_err(describe)
                };
                return Task::perform(run, Action::Ended);
            }
            Action::Stop => {
                if let Some(stop) = self.server.as_mut().and_then(|server| server.stop.take()) {
                    let _ = stop.send(());
                }
            }
            Action::Ended(result) => {
                self.server = None;
                self.error = result.err();
            }
            Action::Check | Action::Download | Action::Start | Action::Use | Action::Tick => {}
        }
        Task::none()
    }

    fn show(&mut self, result: Result<Offer, String>) {
        match result {
            Ok(offer) => self.offer = Some(offer),
            Err(error) => self.error = Some(error),
        }
    }

    fn stopping(&self) -> bool {
        self.server.as_ref().is_some_and(|server| server.stop.is_none())
    }

    fn ready(&self) -> bool {
        self.server.as_ref().is_some_and(|server| matches!(*server.seen.borrow(), Status::Ready { .. })) && !self.stopping()
    }

    /// What the model is doing, for the line under its name.
    fn note(&self) -> Option<String> {
        if self.stopping() {
            return Some(tr("Stopping the model…").into());
        }
        let server = self.server.as_ref()?;
        Some(match &*server.seen.borrow() {
            Status::Loading => tr("Loading the model. This can take a minute…").into(),
            Status::Ready { .. } => tr("Running on this computer").into(),
            Status::Yielded => tr("Unloaded while another program needs the memory. It comes back on its own.").into(),
            Status::Failed(reason) => reason.clone(),
        })
    }
}

fn describe(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

fn folder() -> Result<PathBuf, String> {
    mercury_engine::Session::default_dir().map(|dir| dir.join("turbofit")).map_err(describe)
}

pub(super) fn message(action: Action) -> Message {
    Message::Models(models::Action::Local(action))
}

pub(super) fn update(app: &mut Mercury, action: Action) -> Task<Message> {
    if matches!(action, Action::Use) {
        // The preset and the save both refuse to change the provider during a reply.
        if app.running || !app.local_model.ready() {
            return Task::none();
        }
        let chosen = app.update(Message::Models(models::Action::Preset(models::Preset::TurboFit)));
        return Task::batch([chosen, app.update(Message::Models(models::Action::SaveEndpoint))]);
    }
    app.local_model.update(action, folder()).map(message)
}

pub(super) fn view(app: &Mercury) -> Element<'_, Message> {
    let (state, p) = (&app.local_model, ui::palette(app.dark));
    let act = |label: &'static str, action: Option<Action>| {
        button(text(tr(label)).size(12)).padding([7, 10]).style(button::secondary).on_press_maybe(action.map(message))
    };
    let mut content = column![
        text(tr("Run a model on this computer")).size(14),
        text(tr("Mercury can choose a model that fits, download it and run it here. Your chats with it stay on this computer.")).size(12).color(p.muted),
    ]
    .spacing(8);
    if let Some(offer) = &state.offer {
        let download = if offer.installed {
            row![text(tr("Downloaded")).size(12)]
        } else {
            row![text(tr("Download")).size(12).color(p.muted), text(gigabytes(offer.download_bytes)).size(12)].spacing(6)
        };
        content = content.push(text(offer.name).size(13)).push(
            row![
                download,
                Space::new().width(12),
                text(tr("Memory while running")).size(12).color(p.muted),
                text(gigabytes(offer.memory_bytes)).size(12),
            ]
            .spacing(6),
        );
    }
    if let (Some(download), Some(offer)) = (&state.download, &state.offer) {
        let done = download.done.load(Ordering::Relaxed);
        let share = done as f32 / offer.download_bytes.max(1) as f32;
        content = content
            .push(progress_bar(0.0..=1.0, share).girth(4))
            .push(text(format!("{} / {}", gigabytes(done), gigabytes(offer.download_bytes))).size(12).color(p.muted));
    }
    if let Some(note) = state.note() {
        content = content.push(text(note).size(12).color(p.muted));
    }
    if let Some(error) = &state.error {
        content = content.push(text(error).size(12).color(p.muted));
    }
    let controls = match &state.offer {
        _ if state.server.is_some() => row![
            act("Stop", (!state.stopping()).then_some(Action::Stop)),
            act("Use in chats", (state.ready() && !app.running).then_some(Action::Use)),
        ],
        _ if state.download.is_some() => row![act("Pause", Some(Action::Pause))],
        None if state.checking => row![act("Checking…", None)],
        None => row![act("Check this computer", Some(Action::Check))],
        Some(offer) if offer.installed => row![act("Start", Some(Action::Start))],
        Some(_) => row![act("Download", Some(Action::Download))],
    };
    content.push(controls.spacing(8).align_y(Alignment::Center)).width(Fill).into()
}

/// Sample states for the screen captures.
#[cfg(test)]
pub(super) fn samples() -> Vec<(&'static str, State)> {
    let offer = |installed| Offer {
        id: "maple-preview-tq2",
        name: "Maple Preview 20B-A1B TQ2_0",
        context: 131_072,
        memory_bytes: 7_512_395_296,
        download_bytes: 5_901_782_560,
        installed,
    };
    let (_, seen) = watch::channel(Status::Ready { port: 1, model: "maple-preview-tq2".into(), context: 131_072 });
    let (_, task) = Task::<()>::none().abortable();
    vec![
        ("check", State::default()),
        ("download", State { offer: Some(offer(false)), ..State::default() }),
        ("downloading", State {
            offer: Some(offer(false)),
            download: Some(Download { task, done: Arc::new(AtomicU64::new(2_300_000_000)) }),
            ..State::default()
        }),
        ("start", State { offer: Some(offer(true)), ..State::default() }),
        ("running", State {
            offer: Some(offer(true)),
            server: Some(Server { stop: Some(oneshot::channel().0), seen }),
            ..State::default()
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(installed: bool) -> Offer {
        Offer { id: "m", name: "Model", context: 65536, memory_bytes: 7_200_000_000, download_bytes: 5_900_000_000, installed }
    }

    fn act(state: &mut State, action: Action) {
        drop(state.update(action, Ok("unused".into())));
    }

    fn running(status: Status) -> (State, watch::Sender<Status>, oneshot::Receiver<()>) {
        let ((sender, seen), (stop, stopped)) = (watch::channel(status), oneshot::channel());
        (State { server: Some(Server { stop: Some(stop), seen }), ..State::default() }, sender, stopped)
    }

    #[test]
    fn nothing_downloads_until_it_is_requested_and_pausing_allows_another_start() {
        let mut state = State::default();
        act(&mut state, Action::Checked(Ok(offer(false))));
        assert!(state.download.is_none() && state.server.is_none());
        act(&mut state, Action::Download);
        assert!(state.download.is_some());
        act(&mut state, Action::Start);
        assert!(state.server.is_none(), "a model cannot start while it downloads");
        act(&mut state, Action::Pause);
        assert!(state.download.is_none());
        act(&mut state, Action::Downloaded(Ok(offer(true))));
        assert!(state.offer.unwrap().installed);
    }

    #[test]
    fn stopping_is_requested_once_and_the_model_counts_as_running_until_it_ends() {
        let (mut state, _sender, mut stopped) = running(Status::Ready { port: 1, model: "m".into(), context: 1 });
        assert!(state.ready());
        act(&mut state, Action::Stop);
        assert!(stopped.try_recv().is_ok() && state.stopping() && !state.ready());
        act(&mut state, Action::Stop);
        act(&mut state, Action::Start);
        assert!(state.stopping(), "a second model must wait for the first to end");
        act(&mut state, Action::Ended(Ok(())));
        assert!(state.server.is_none() && state.error.is_none());
    }

    #[test]
    fn each_status_is_explained_and_errors_are_kept() {
        let (mut state, sender, _stopped) = running(Status::Loading);
        let loading = state.note().unwrap();
        sender.send_replace(Status::Yielded);
        assert!(state.note().unwrap() != loading && !state.ready());
        sender.send_replace(Status::Failed("no memory".into()));
        assert_eq!(state.note().unwrap(), "no memory");
        act(&mut state, Action::Ended(Err("port in use".into())));
        assert_eq!((state.error.as_deref(), state.note()), (Some("port in use"), None));
        assert_eq!(gigabytes(5_901_782_560), "5.9 GB");
    }

    #[test]
    fn a_running_model_becomes_the_chat_provider_only_when_chosen() {
        crate::interaction_tests::isolated_ui_test(|| {
            let (mut app, _) = crate::Mercury::new();
            let before = app.config.base_url.clone();
            let _ = app.update(message(Action::Use));
            assert_eq!(app.config.base_url, before, "nothing is running yet");
            let (state, _sender, _stopped) = running(Status::Ready { port: 1, model: "m".into(), context: 1 });
            app.local_model = state;
            let _ = app.update(message(Action::Use));
            assert_eq!((app.config.base_url.as_str(), app.config.model.as_str()), ("http://localhost:8091/v1", "auto"));
            drop(view(&app));
        });
    }
}
