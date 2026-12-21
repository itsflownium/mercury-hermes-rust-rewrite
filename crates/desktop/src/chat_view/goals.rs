use super::*;

impl Mercury {
    pub(super) fn goal_owns(&self, request: &Request) -> bool {
        request.epoch == self.run_id
            && self.chat.sid.as_deref() == Some(request.sid.as_str())
            && self.chat.ready
            && self
                .chat
                .connection
                .as_ref()
                .is_some_and(|connection| Arc::ptr_eq(connection, &request.connection))
    }

    /// Re-read the selected chat's goal. A native Mercury gateway serves the call; a stock one
    /// has no session control, so the row stays absent there.
    pub(crate) fn refresh_goal(&mut self) -> Task<Message> {
        let (Some(connection), Some(sid)) = (self.chat.connection.clone(), self.chat.sid.clone())
        else {
            return Task::none();
        };
        if !self
            .chat
            .goal
            .may_read(self.chat.ready, connection.is_open(), connection.is_stock())
        {
            return Task::none();
        }
        let request = Arc::new(Request {
            connection,
            epoch: self.run_id,
            sid,
            revision: String::new(),
            cancel: CancellationToken::new(),
        });
        self.chat.goal.target = Some((request.sid.clone(), request.epoch));
        self.chat.goal.reading = Some(request.clone());
        Task::perform(
            async move {
                let result = request
                    .connection
                    .request("session.control.read", json!({"session_id": request.sid}))
                    .await;
                Reply {
                    request,
                    op: Op::Read,
                    result,
                }
            },
            |reply| Message::Goal(Action::Finished(reply)),
        )
    }

    /// Dismiss the selected goal once. Only a fresh snapshot of an idle goal offers this, and the
    /// sent revision is the one the gateway rechecks before it clears anything.
    pub(crate) fn dismiss_goal(&mut self) -> Task<Message> {
        let now = now_ms();
        let (Some(connection), Some(sid)) = (self.chat.connection.clone(), self.chat.sid.clone())
        else {
            return Task::none();
        };
        let Some(revision) =
            self.chat
                .goal
                .dismissal(&sid, self.run_id, now, self.running, self.chat.ready)
        else {
            return Task::none();
        };
        let request = Arc::new(Request {
            connection,
            epoch: self.run_id,
            sid,
            revision,
            cancel: CancellationToken::new(),
        });
        self.chat.goal.pending = Some(request.clone());
        Task::perform(
            async move {
                let params = json!({
                    "session_id": request.sid,
                    "action": "goal.clear",
                    "args": {"revision": request.revision},
                });
                let result = request.connection.request("session.control", params).await;
                Reply {
                    request,
                    op: Op::Clear,
                    result,
                }
            },
            |reply| Message::Goal(Action::Finished(reply)),
        )
    }

    /// Event kinds the transcript dispatch does not name itself. The owner's pushed control
    /// snapshot is applied here, so the dispatch's default arm stays one arm.
    pub(crate) fn accept_other_event(&mut self, frame: &Value) {
        if frame["type"] == "session.control.update" {
            self.accept_goal_event(&frame["payload"]);
        }
    }

    /// A `session.control` snapshot the gateway pushed for this chat.
    pub(crate) fn accept_goal_event(&mut self, payload: &Value) {
        let Some(sid) = self.chat.sid.clone() else {
            return;
        };
        self.chat.goal.learn(payload, &sid, self.run_id, now_ms());
    }

    pub(crate) fn finish_goal(&mut self, reply: Reply) -> Task<Message> {
        let Reply {
            request,
            op,
            result,
        } = reply;
        match op {
            Op::Read => {
                if !self
                    .chat
                    .goal
                    .reading
                    .as_ref()
                    .is_some_and(|reading| Arc::ptr_eq(reading, &request))
                {
                    return Task::none();
                }
                self.chat.goal.reading = None;
                if !self.goal_owns(&request) {
                    return Task::none();
                }
                match result {
                    Ok(value) => {
                        self.chat
                            .goal
                            .learn(&value, &request.sid, request.epoch, now_ms())
                    }
                    Err(error) => self.chat.goal.failed(error),
                }
            }
            Op::Clear => {
                if !self
                    .chat
                    .goal
                    .pending
                    .as_ref()
                    .is_some_and(|pending| Arc::ptr_eq(pending, &request))
                {
                    return Task::none();
                }
                self.chat.goal.pending = None;
                if !self.goal_owns(&request) {
                    return Task::none();
                }
                match result {
                    Ok(value) => {
                        self.chat
                            .goal
                            .learn(&value, &request.sid, request.epoch, now_ms());
                        self.note(crate::tr_format!(
                            "Goal dismissed",
                            "目标已关闭",
                            "目標已關閉"
                        ));
                    }
                    Err(error) => {
                        // Withhold the action until a read answers again.
                        self.chat.goal.error = Some(error.clone());
                        self.error(error);
                        return self.refresh_goal();
                    }
                }
            }
        }
        Task::none()
    }

    pub(crate) fn update_goal(&mut self, action: Action) -> Task<Message> {
        match action {
            Action::Tick => {
                let now = now_ms();
                if self
                    .chat
                    .goal
                    .should_read(self.chat.session_id(), self.run_id, now)
                {
                    return self.refresh_goal();
                }
                Task::none()
            }
            Action::Dismiss => self.dismiss_goal(),
            Action::Finished(reply) => self.finish_goal(reply),
        }
    }
}
