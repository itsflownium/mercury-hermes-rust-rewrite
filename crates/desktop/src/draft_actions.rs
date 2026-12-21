use super::*;

impl Mercury {
    pub(super) fn draft_timer(&self) -> Task<Message> {
        let revision = self.draft_revision;
        Task::perform(
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(180)).await;
                revision
            },
            Message::DraftIdle,
        )
    }
    pub(super) fn save_draft(&self) -> Result<(), String> {
        if self.chat.remote_not_ready() {
            return Ok(());
        }
        if let Some(current) = &self.current {
            let draft = self.composer.text();
            let path = current.directory.join("draft.txt");
            if draft.trim().is_empty() {
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.to_string()),
                }
            } else {
                let temp = current.directory.join("draft.tmp");
                std::fs::write(&temp, draft).map_err(|e| e.to_string())?;
                std::fs::rename(temp, path).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
    /// The remote scope of chat `id`, including rows outside the currently open scope.
    pub(super) fn window_scope(&self, id: &str) -> WindowScope {
        if !self.chat.is_remote() {
            return WindowScope::default();
        }
        let summary = self.sessions.iter().find(|summary| summary.id == id);
        let (project, roster) = summary.map_or_else(
            || (self.chat.scope.clone(), self.chat.roster_audience.clone()),
            |summary| (summary.project_id.clone(), summary.roster_audience.clone()),
        );
        WindowScope {
            project: project.filter(|_| roster.is_none()),
            roster,
        }
    }
    /// Wake listening holds the microphone without speaking over dictation.
    pub(super) fn reads_replies_now(&self) -> bool {
        let voice = &self.voice;
        let dictating = !voice.wake_listening && (voice.recording || voice.authorizing);
        (voice.preferences.auto_read || voice.conversation)
            && voice.speech_unavailable().is_none()
            && !dictating
            && !voice.finishing
    }
    /// Read a finished reply aloud during auto-read or a voice conversation.
    pub(super) fn read_finished_reply(&mut self) -> Task<Message> {
        self.voice.end_unspoken_conversation();
        let wait_for_dictation = self.voice.defer_automatic_reply();
        if (self.reads_replies_now() || wait_for_dictation)
        && let Some((turn_index, turn))=self.history.turns.iter().enumerate().next_back()
        && turn.status==mercury_engine::Status::Complete
        && let Some((entry_index,Entry::Assistant{text,..}))=turn.entries.iter().enumerate().rev().find(|(_,entry)|matches!(entry,Entry::Assistant{text,..} if !text.trim().is_empty())) {
        return self.read_reply(format!("{turn_index}:{entry_index}"), text.clone());
    }
        Task::none()
    }
    pub(super) fn save_tabs(&mut self) {
        if self.secondary {
            return;
        }
        if self.connections.config.mode != connections::Mode::Local {
            return;
        }
        if let Some(library) = &self.library
            && let Err(error) = self.tabs.save(library.root())
        {
            self.error(crate::tr_format!(
                "Could not save session tabs: {error}",
                "无法保存会话标签页：{error}",
                "無法儲存工作階段分頁：{error}"
            ));
        }
    }
    pub(super) fn clear_draft_files(&mut self) {
        if !self.draft_files.files.is_empty()
            && let Some(current) = &self.current
            && let Err(error) = self.draft_files.replace(&current.directory, vec![])
        {
            self.error(error);
        }
    }
    /// Ends the composer draft. A clipboard read or capture started for it checks this before it
    /// lands, so a delayed result cannot join the next draft of the same chat.
    pub(super) fn advance_draft_epoch(&mut self) {
        self.draft_epoch = self.draft_epoch.wrapping_add(1);
        // Discarded callbacks cannot release their slots in the next draft.
        self.draft_files.pending = 0;
        self.draft_files.picking = None;
        #[cfg(feature = "video-frames")]
        {
            self.draft_files.video = None;
        }
    }
    pub(super) fn visible_session(&self, summary: &SessionSummary) -> bool {
        !hides_as_draft(
            self.fresh_draft,
            self.chat.is_remote(),
            self.current
                .as_ref()
                .is_some_and(|current| current.id == summary.id),
        )
    }
    pub(super) fn open_chat(&mut self, summary: SessionSummary) {
        self.open_gateway_chat(summary);
    }
    pub(super) fn create_chat(&mut self) {
        if self.running {
            return;
        }
        if self.connections.config.mode != connections::Mode::Local {
            self.create_gateway_chat();
            return;
        }
        if self.draft_files.pending > 0 {
            self.note(tr(
                "Wait for the attachment to finish before opening another tab.",
            ));
            return;
        }
        self.voice.stop_all();
        if self
            .current
            .as_ref()
            .is_some_and(|summary| tabs::draft_surface(summary, &self.history))
            && self.composer.text().trim().is_empty()
            && self.draft_files.files.is_empty()
            && self.draft_files.pending == 0
            && self.current.as_ref().is_some_and(|current| {
                current.project_id.as_deref()
                    == self.project.as_ref().map(|project| project.id.as_str())
            })
        {
            self.fresh_draft = true;
            self.screen = Screen::Chat;
            if let Some(current) = &self.current {
                self.tabs.activate(current, true);
            }
            self.save_tabs();
            return;
        }
        let Some(library) = self.library.clone() else {
            return;
        };
        let project = self.project.as_ref().map(|project| project.id.clone());
        let reusable = self
            .tabs
            .reusable(&library, project.as_deref())
            .or_else(|| {
                library
                    .sessions(project.as_deref())
                    .ok()
                    .and_then(|sessions| sessions.into_iter().find(tabs::pristine))
            });
        if let Some(summary) = reusable {
            let id = summary.id.clone();
            self.open_chat(summary);
            if self
                .current
                .as_ref()
                .is_some_and(|current| current.id == id)
            {
                return;
            }
        }
        self.create_gateway_chat();
    }
}
