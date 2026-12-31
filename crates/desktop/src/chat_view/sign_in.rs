//! A selected chat's history read refused for an expired gateway sign-in stays painted,
//! parks the ordinary retry loop and offers one explicit browser sign-in for the same owner.
use super::*;
use crate::{gateway_oauth, ui};
use iced::{Alignment, Fill, widget::{Space, button, column, container, row, text}};

#[derive(Default)]
pub(crate) struct Pending {
    pub(super) busy: bool,
}

/// The OAuth-managed route this chat belongs to, when its gateway can sign in with the browser.
fn oauth_origin(app: &Mercury) -> Option<(PathBuf, String)> {
    let root = app.library.as_ref()?.root().to_owned();
    let connection = app.chat.connection.clone()?;
    if !matches!(&connection.route, remote::Route::Remote { token, .. } if token.is_empty()) {
        return None;
    }
    let origin = connection.route.auth_origin()?.to_owned();
    // A connection edited after the refusal must not supply a different sign-in target.
    (remote::Route::selected(&root, &app.connections).ok().as_ref() == Some(&connection.route))
        .then_some((root, origin))
}

pub(crate) fn strip<'a>(app: &'a Mercury, notice: String, p: ui::Palette) -> Option<Element<'a, Message>> {
    let mut line = row![ui::icon("warning", 12, p.muted), text(notice).size(11).color(p.muted)]
        .spacing(6).align_y(Alignment::Center);
    if let Some(state) = &app.chat.sign_in {
        line = line.push(button(text(tr("Sign in again")).size(11))
            .on_press_maybe((!state.busy).then_some(Message::RetryConnection))
            .padding([3, 8]).style(ui::quiet_button));
    } else if app.chat.is_remote() && app.chat.session_id().is_some() {
        line = line.push(button(text(crate::tr_format!("Retry", "重试", "重試")).size(11))
            .on_press(Message::RetryConnection).padding([3, 8]).style(ui::quiet_button));
    }
    Some(line.into())
}

/// A chat with no painted transcript clears the pane with the sign-in prompt instead of a welcome.
pub(crate) fn overlay(app: &Mercury) -> Option<Element<'_, Message>> {
    let state = app.chat.sign_in.as_ref()?;
    if !app.history.turns.is_empty() { return None; }
    let p = ui::palette(app.dark);
    let sign_in = button(text(tr("Sign in again")).size(12))
        .on_press_maybe((!state.busy).then_some(Message::RetryConnection))
        .padding([6, 12]).style(ui::quiet_button);
    Some(container(column![
        text(tr("Your gateway signed you out")).size(15).font(ui::medium()).color(p.foreground),
        text(tr("Sign in again to reconnect. Your chats and settings are safe.")).size(12).color(p.muted),
        Space::new().height(4),
        row![sign_in].align_y(Alignment::Center),
    ].spacing(10).width(Fill).align_x(Alignment::Center)).padding(20).center_x(Fill).into())
}

impl Mercury {
    pub(super) fn require_gateway_sign_in(&mut self) -> Task<Message> {
        self.chat.sign_in = Some(Pending::default());
        self.approvals.clear();
        self.subagents.clear();
        self.chat.pending_queue.clear();
        self.chat.pending_plugin = None;
        self.chat.quick_prompt = None;
        self.running = false;
        self.stopping = false;
        self.chat.mark_unready();
        Task::none()
    }

    /// One click runs one browser sign-in for the refused chat's own gateway.
    pub(super) fn sign_in_again(&mut self) -> Task<Message> {
        let Some((root, origin)) = oauth_origin(self) else { return Task::none(); };
        let state = self.chat.sign_in.get_or_insert_with(Pending::default);
        if state.busy { return Task::none(); }
        state.busy = true;
        let epoch = self.run_id;
        Task::perform(async move {
            // The refused session is revoked before the browser approves a new one.
            let _ = gateway_oauth::sign_out(&root, &origin).await;
            gateway_oauth::browser_sign_in(root.clone(), origin.clone(), super::super::open_url).await
                .and_then(|pending| pending.save(&root, &origin))
        }, move |result| Message::Gateway(epoch, remote::Update::Reauthenticated(result)))
    }

    pub(super) fn finish_sign_in(&mut self, result: Result<(), String>) -> Task<Message> {
        let Some(state) = self.chat.sign_in.as_mut() else { return Task::none(); };
        state.busy = false;
        match result {
            Ok(()) => self.resume_after_sign_in(),
            Err(error) => {
                self.error(crate::tr_format!("Sign in failed: {error}", "登录失败：{error}", "登入失敗：{error}"));
                Task::none()
            }
        }
    }

    /// Resume the same stored session on the same owner under the fresh sign-in.
    fn resume_after_sign_in(&mut self) -> Task<Message> {
        let Some(root) = self.library.as_ref().map(|library| library.root().to_owned()) else { return Task::none(); };
        let route = match remote::Route::selected(&root, &self.connections) {
            Ok(route @ remote::Route::Remote { .. }) => route,
            Ok(_) => return Task::none(),
            Err(error) => { self.error(error); return Task::none(); }
        };
        let sid = self.chat.sid.clone();
        let previous = self.chat.connection.as_ref().map(|connection| connection.route.clone());
        self.chat.sign_in = None;
        self.chat.offline = false;
        if previous.as_ref() != Some(&route) {
            if let Some(old) = previous && let Some(connection) = self.gateway_pool.remove(&old) { connection.close(); }
            let connection = self.pooled_gateway(root, route.clone());
            self.chat.connection = Some(connection);
        }
        if let (Some(library), Some(key)) = (&self.library, route.view_key()) && let Some(id) = &sid {
            let dir = remote::cache(&library.root().join("gateway-views"), &key);
            if let Err(error) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join("last-general-session"), id)) {
                self.error(error.to_string());
            }
        }
        // A new login may be another account: replace cached sidebar rows with its listing.
        self.sessions.clear();
        let refresh = if sid.is_some() { self.refresh_gateway_chat() } else { Task::none() };
        self.list_gateway_chats();
        refresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction_tests::{click_label, element_texts, isolated_ui_test};

    fn oauth_chat(app: &mut Mercury) -> (PathBuf, SessionSummary) {
        let root = app.library.as_ref().unwrap().root().to_owned();
        let origin = "https://history-reauth.example".to_owned();
        gateway_oauth::save_stock_fixture_login(&root, &origin);
        app.connections.config.mode = crate::connections::Mode::Remote;
        app.connections.config.url.clone_from(&origin);
        app.refresh_gateway_route();
        let key = app.chat.connection.as_ref().unwrap().route.view_key().unwrap();
        let summary = remote::remote_summary(&root, &key, &json!({"id":"remote-a","title":"Saved chat"})).unwrap();
        app.sessions = vec![summary.clone()];
        app.open_gateway_chat(summary.clone());
        app.chat.tasks.clear();
        app.chat.ready = true;
        app.chat.draft_loaded = true;
        (root, summary)
    }

    #[test]
    fn a_refused_history_read_keeps_the_painted_chat_and_offers_sign_in() {
        isolated_ui_test(|| {
            let (mut app, _boot) = Mercury::new();
            let (_root, summary) = oauth_chat(&mut app);
            app.history.turns.push(mercury_engine::Turn {
                message_times: vec![], prompt: "hello".into(), model: "remote-model".into(),
                context: String::new(), attachments: vec![], entries: vec![],
                status: mercury_engine::Status::Complete,
            });
            app.rebuild_markdown();
            app.composer = text_editor::Content::with_text("still typing");
            let _ = app.gateway_update(remote::Update::SignInRequired);

            assert_eq!(app.current.as_ref().map(|current| current.id.as_str()), Some(summary.id.as_str()));
            assert_eq!(app.history.turns.len(), 1, "the painted transcript stays");
            assert_eq!(app.composer.text().trim(), "still typing", "the draft stays editable");
            assert_eq!(app.chat.sid.as_deref(), Some("remote-a"), "the resume target stays");
            assert!(app.connection_lost(), "Send is held while the sign-in is required");
            assert_eq!(app.connection_notice().as_deref(),
                Some("Sign in again to reconnect. Your chats and settings are safe."));
            let shown = element_texts(app.composer_view());
            assert!(shown.iter().any(|text| text == "Sign in again"), "the strip offers sign in: {shown:?}");
            assert!(!shown.iter().any(|text| text == "Retry"), "no dead retry on a refused sign-in");
            let clicks = click_label(app.composer_view(), "Sign in again");
            assert!(clicks.iter().any(|message| matches!(message, Message::RetryConnection)));
            assert!(super::super::sign_in::overlay(&app).is_none(), "a painted chat keeps its transcript");
            let send = app.update_inner(Message::Send);
            assert!(iced_runtime::task::into_stream(send).is_none(), "Send is held");
            assert!(app.chat.pending.is_none());
        });
    }

    #[test]
    fn an_unpainted_refused_chat_shows_the_sign_in_pane() {
        isolated_ui_test(|| {
            let (mut app, _boot) = Mercury::new();
            oauth_chat(&mut app);
            let _ = app.gateway_update(remote::Update::SignInRequired);
            let pane = super::super::sign_in::overlay(&app).expect("the refused empty chat has a pane");
            let labels = element_texts(pane);
            assert!(labels.iter().any(|label| label == "Your gateway signed you out"), "{labels:?}");
            assert!(labels.iter().any(|label| label == "Sign in again"), "{labels:?}");
        });
    }

    #[test]
    fn a_failed_sign_in_keeps_the_prompt_and_an_unrelated_chat_ignores_the_result() {
        isolated_ui_test(|| {
            let (mut app, _boot) = Mercury::new();
            oauth_chat(&mut app);
            let _ = app.gateway_update(remote::Update::Reauthenticated(Ok(())));
            assert!(app.chat.sign_in.is_none(), "an unsolicited completion changes nothing");

            let _ = app.gateway_update(remote::Update::SignInRequired);
            let run = app.run_id;
            let _ = app.gateway_update(remote::Update::Reauthenticated(Err("browser closed".into())));
            assert!(app.chat.sign_in.is_some(), "the prompt stays after a failed sign-in");
            assert!(!app.chat.sign_in.as_ref().unwrap().busy, "the button can be pressed again");
            assert_eq!(app.run_id, run, "nothing was resumed");
            assert_eq!(app.chat.sid.as_deref(), Some("remote-a"));
            let banner = app.banner.as_ref().expect("the failure is reported");
            assert!(banner.error && banner.text.contains("Sign in failed: browser closed"), "{}", banner.text);
            let clicks = click_label(app.composer_view(), "Sign in again");
            assert!(clicks.iter().any(|message| matches!(message, Message::RetryConnection)));
        });
    }

    #[test]
    fn sign_in_resumes_the_same_session_on_the_new_login_and_stays_single_flight() {
        isolated_ui_test(|| {
            let (mut app, _boot) = Mercury::new();
            let (root, _summary) = oauth_chat(&mut app);
            let origin = app.chat.connection.as_ref().unwrap().route.auth_origin().unwrap().to_owned();
            let old_route = app.chat.connection.as_ref().unwrap().route.clone();
            let _ = app.gateway_update(remote::Update::SignInRequired);

            let first = app.retry_chat_connection();
            assert!(app.chat.sign_in.as_ref().unwrap().busy, "the click owns the sign-in");
            let second = app.retry_chat_connection();
            assert!(iced_runtime::task::into_stream(second).is_none(), "a second click starts nothing");
            assert!(!iced_runtime::task::into_stream(first).is_none(), "the first click runs the sign-in");
            let clicks = click_label(app.composer_view(), "Sign in again");
            assert!(!clicks.iter().any(|message| matches!(message, Message::RetryConnection)),
                "the busy control is disabled");

            // The browser sign-in stores a fresh login with a new view binding.
            gateway_oauth::PendingSignIn::fixture(&root, &origin).save(&root, &origin).unwrap();
            let run = app.run_id;
            let _ = app.gateway_update(remote::Update::Reauthenticated(Ok(())));
            assert!(app.chat.sign_in.is_none(), "the prompt clears after sign-in");
            assert_eq!(app.chat.sid.as_deref(), Some("remote-a"), "the same stored session is resumed");
            assert_ne!(app.run_id, run, "the watcher is restarted on the same owner");
            let current = app.chat.connection.as_ref().unwrap().route.clone();
            assert!(current != old_route, "the new login's view binding owns the chat");
            assert!(remote::Route::selected(&root, &app.connections).ok().as_ref() == Some(&current));
            assert!(!app.gateway_pool.contains_key(&old_route), "the refused login leaves the pool");
            let key = current.view_key().unwrap();
            let dir = remote::cache(&root.join("gateway-views"), &key);
            assert_eq!(std::fs::read_to_string(std::path::Path::new(&dir).join("last-general-session")).unwrap(), "remote-a");
            app.chat.tasks.clear();
        });
    }

    #[test]
    fn a_token_gateway_never_starts_an_oauth_sign_in() {
        isolated_ui_test(|| {
            let (mut app, _boot) = Mercury::new();
            let root = app.library.as_ref().unwrap().root().to_owned();
            let origin = "https://token-owner.example";
            app.connections.config.mode = crate::connections::Mode::Remote;
            app.connections.config.url = origin.into();
            crate::connections::save_test_token(&root, origin, "fixture-token").unwrap();
            app.refresh_gateway_route();
            let key = app.chat.connection.as_ref().unwrap().route.view_key().unwrap();
            let summary = remote::remote_summary(&root, &key, &json!({"id":"token-chat"})).unwrap();
            app.open_gateway_chat(summary);
            app.chat.tasks.clear();
            app.chat.sign_in = Some(Pending::default());
            let task = app.retry_chat_connection();
            assert!(iced_runtime::task::into_stream(task).is_none(), "a pasted token has no browser sign-in");
            assert!(!app.chat.sign_in.as_ref().unwrap().busy);
        });
    }
}
