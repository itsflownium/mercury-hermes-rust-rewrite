use super::*;

impl Mercury {
    pub(super) fn gateway_control(&self, method: &'static str, mut params: Value) -> Task<Message> {
        let (Some(conn), Some(sid)) = (self.chat.connection.clone(), self.chat.sid.as_ref()) else {
            return Task::none();
        };
        params["session_id"] = json!(sid);
        let epoch = self.run_id;
        Task::perform(
            async move { conn.request(method, params).await },
            move |result| Message::Gateway(epoch, remote::Update::Controlled(result)),
        )
    }
    pub fn rename_gateway(&self, title: String, epoch: u64) -> Result<Task<Message>, String> {
        let (Some(conn), Some(sid)) = (self.chat.connection.clone(), self.chat.sid.clone()) else {
            return Err(tr("The chat is not connected to its profile gateway.").into());
        };
        let params = json!({"session_id":sid,"title":title.clone()});
        Ok(Task::perform(
            async move { conn.request("session.title", params).await.map(|_| title) },
            move |result| Message::Gateway(epoch, remote::Update::Renamed(result)),
        ))
    }
    pub fn set_gateway_pin(&mut self, id: String, pinned: bool) -> Result<Task<Message>, String> {
        let conn = self.chat_connection()?;
        let message_id = id.clone();
        let epoch = self.run_id;
        Ok(Task::perform(
            async move {
                conn.request(
                    "catalog.session.set",
                    json!({"session_id":id,"pinned":pinned}),
                )
                .await
            },
            move |result| Message::CatalogPinned(epoch, message_id, pinned, result),
        ))
    }
    pub fn set_gateway_archive(
        &mut self,
        id: String,
        archived: bool,
    ) -> Result<Task<Message>, String> {
        let conn = self.chat_connection()?;
        let message_id = id.clone();
        let epoch = self.run_id;
        Ok(Task::perform(
            async move {
                conn.request(
                    "catalog.session.set",
                    json!({"session_id":id,"archived":archived}),
                )
                .await
            },
            move |result| Message::CatalogSessionChanged(epoch, message_id, archived, result),
        ))
    }
    pub fn interrupt_gateway(&mut self) -> Task<Message> {
        if !self.running || !self.chat.ready {
            return Task::none();
        }
        self.stopping = true;
        self.gateway_control(
            "session.interrupt",
            json!({"execution_generation":self.chat.generation}),
        )
    }
    pub fn change_pending(&self, sid: String, id: String, action: QueueAction) -> Task<Message> {
        if self.current.as_ref().is_none_or(|c| c.id != sid) || !self.chat.ready {
            return Task::none();
        }
        let Some(entry) = self.chat.pending_queue.iter().find(|entry| entry.id == id) else {
            return Task::none();
        };
        match action {
            QueueAction::Resume if entry.status == "parked" => {
                self.gateway_control("prompt.resume_parked", json!({"admission_id":id}))
            }
            QueueAction::Cancel if matches!(entry.status.as_str(), "queued" | "parked") => {
                self.gateway_control("prompt.cancel", json!({"admission_id":id}))
            }
            QueueAction::MarkInterrupted(generation)
                if entry.status == "unknown" && entry.generation == generation =>
            {
                self.gateway_control(
                    "prompt.resolve_unknown",
                    json!({"admission_id":id,"execution_generation":generation}),
                )
            }
            _ => Task::none(),
        }
    }
    pub fn answer_gateway(&self, prompt: String, generation: u64, yes: bool) -> Task<Message> {
        if !self
            .approvals
            .iter()
            .any(|a| a.call.id == prompt && a.generation == generation)
        {
            return Task::none();
        }
        self.gateway_control(
            "approval.respond",
            json!({"prompt_id":prompt, "request_id":prompt,
        "execution_generation":generation, "choice":if yes { "once" } else { "deny" }}),
        )
    }
    pub fn submit_gateway(&mut self, prompt: String) -> Task<Message> {
        self.submit_gateway_prompt(prompt, true)
    }

    pub(in super::super) fn submit_gateway_prompt(
        &mut self,
        prompt: String,
        from_composer: bool,
    ) -> Task<Message> {
        let origin = if from_composer {
            Origin::Composer
        } else {
            Origin::QuickEntry
        };
        let files = if from_composer {
            self.draft_files.files.clone()
        } else {
            Vec::new()
        };
        self.submit_gateway_message(prompt, files, origin, None)
    }

    /// The composer's explicit interrupt: the reply keeps streaming until the gateway has
    /// stored this send, which then runs ahead of the waiting queue as a turn of its own.
    pub(in super::super) fn submit_gateway_interrupt(&mut self, prompt: String) -> Task<Message> {
        // The admission carries only finished files, so a loading one would be left behind.
        if self.draft_files.pending > 0 {
            self.note(tr("Wait for the attachment to finish before queueing."));
            return Task::none();
        }
        // A stock gateway has no interrupting admission: Send now is refused, never queued.
        if self
            .chat
            .connection
            .as_ref()
            .is_some_and(|conn| conn.is_stock())
        {
            self.note(tr(
                "This reply cannot be interrupted. Wait for it to finish, or queue the message.",
            ));
            return Task::none();
        }
        let target = self.chat.active_admission.clone().filter(|_| self.running);
        if self.running && target.is_none() {
            self.note(tr(
                "This reply cannot be interrupted. Wait for it to finish, or queue the message.",
            ));
            return Task::none();
        }
        let files = self.draft_files.files.clone();
        self.submit_gateway_message(prompt, files, Origin::Composer, target)
    }

    /// Replay a turn from the transcript with its own prompt and attachments. It never reads the
    /// composer's draft and never consumes it: a resend is a second copy of an old turn, not a
    /// new one.
    pub(in super::super) fn resend_turn(&mut self, turn: usize) -> Task<Message> {
        let Some(saved) = self.history.turns.get(turn) else {
            return Task::none();
        };
        let prompt = saved.prompt.clone();
        let files = saved.attachments.clone();
        if prompt.trim().is_empty() && files.is_empty() {
            self.note(tr("This turn has nothing to resend."));
            return Task::none();
        }
        if let Some(refusal) = self.unavailable_originals(&files) {
            self.error(refusal);
            return Task::none();
        }
        self.submit_gateway_message(prompt, files, Origin::Transcript, None)
    }

    /// The first attached original this profile can no longer read, named for the user. A resend
    /// refuses instead of quietly becoming the text-only question.
    pub(super) fn unavailable_originals(
        &self,
        files: &[mercury_engine::Attachment],
    ) -> Option<String> {
        if files.is_empty() {
            return None;
        }
        let Some(directory) = self
            .current
            .as_ref()
            .map(|current| current.directory.as_path())
        else {
            return Some(tr("Open the chat before resending a turn with attachments").to_owned());
        };
        files.iter().find_map(|file| {
            file.validate_snapshot(directory).err().map(|error| {
                crate::tr_format!(
                    "Cannot resend {}: {error}. Attach it again from the composer.",
                    "无法重新发送 {}：{error}。请从输入框重新附加。",
                    "無法重新傳送 {}：{error}。請從輸入框重新附加。",
                    file.name
                )
            })
        })
    }

    /// Submit `prompt` with exactly `files` on behalf of `origin`. A composer send reads the
    /// draft; a transcript resend hands over the old turn's own references.
    pub(in super::super) fn submit_gateway_message(
        &mut self,
        prompt: String,
        files: Vec<mercury_engine::Attachment>,
        origin: Origin,
        interrupt: Option<String>,
    ) -> Task<Message> {
        if self.chat.submitting {
            return Task::none();
        }
        if self.slash.history_busy == Some(self.run_id) {
            return Task::none();
        }
        if !self.chat.ready && !self.chat.pause.active() {
            self.error(tr("Wait for the chat to connect before sending."));
            return Task::none();
        }
        let (Some(conn), Some(sid), Some(current)) = (
            self.chat.connection.clone(),
            self.chat.sid.as_ref(),
            self.current.as_ref(),
        ) else {
            return Task::none();
        };
        let mut params = json!({"session_id":sid,"text":prompt});
        if !files.is_empty() {
            params["attachments"] = json!(files);
        }
        let local = conn.route == remote::Route::Local;
        if self.chat.held.applying {
            self.note(tr(
                "Wait for your new chat settings to apply before sending.",
            ));
            return Task::none();
        }
        if self.running && self.chat.held.blocks_queue() {
            self.note(tr(
                "This reply keeps its model. Send when it finishes to use your new choice.",
            ));
            return Task::none();
        }
        let text_only_endpoint = if local
            && files
                .iter()
                .any(|file| file.media_type.starts_with("image/"))
        {
            self.models
                .selected_image_support(&self.config)
                .and_then(|(endpoint, supported)| (!supported).then_some(endpoint))
        } else {
            None
        };
        let provider = self.config.clone();
        let options = self.models.options.clone();
        let explicit = self.chat.settings_explicit;
        // Retrying text after changing settings is a new intentional submission.
        // These client fields never enter the gateway wire payload.
        if local {
            params["client_model"] = json!(provider.model);
            params["client_options"] = json!(options);
            params["client_provider"] = json!(provider.base_url);
        }
        // An idle retry of an uncertain interrupt goes back out as that interrupt, naming its target.
        let interrupt = interrupt.or_else(|| {
            retry_interrupt(
                self.chat.pending.as_ref(),
                &params,
                origin,
                self.running,
                conn.is_stock(),
            )
        });
        // A retry keeps the turn its interrupted submission named: replaying that receipt must
        // never stop the turn which replaced it.
        let interrupt = interrupt
            .map(|target| kept_target(self.chat.pending.as_ref(), &params, origin, &target));
        if let Some(target) = &interrupt {
            params["interrupt_admission_id"] = json!(target);
        }
        // The same draft switching how it is sent would reuse the uncertain submission's identity,
        // and the gateway would replay the original action instead of the new one. Keep the
        // original submission and its files: the user retries that action, or edits the prompt.
        let retry = self
            .chat
            .pending
            .as_ref()
            .filter(|pending| pending.same_submission(&params, origin));
        if retry.is_some_and(|pending| pending.interrupts() != interrupt.is_some()) {
            self.note(tr("Your last message is still being confirmed. Retry it, or edit it to send something new."));
            return Task::none();
        }
        let id = retry
            .map(|pending| pending.id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        self.chat.pending = Some(PendingSubmission {
            id: id.clone(),
            params: params.clone(),
            origin,
        });
        self.chat.submitting = true;
        let selection = conn.select_settings();
        let sid = sid.clone();
        if local {
            params.as_object_mut().unwrap().remove("client_model");
            params.as_object_mut().unwrap().remove("client_options");
            params.as_object_mut().unwrap().remove("client_provider");
        }
        params["submission_id"] = json!(id);
        if queue_flag(self.running, interrupt.as_deref()) {
            params["queued"] = json!(true);
        }
        let directory = current.directory.clone();
        let hold = self.chat.pause.active().then(|| {
            self.chat
                .pause
                .hold(self.chat.detach.clone().unwrap_or_default())
        });
        if hold.is_some() {
            self.note(tr("Message held until the reply finishes continuing."));
        }
        let epoch = self.run_id;
        Task::perform(
            async move {
                let result = async {
            if let Some(hold) = hold { hold.await?; }
            if matches!(&conn.route, remote::Route::Remote { .. }) && !files.is_empty() {
                use base64::{Engine, engine::general_purpose::STANDARD};
                // `image.attach_bytes` is scoped to the socket's subscription, which a reconnect
                // drops; `prompt.submit` repairs itself, an upload did not.
                conn.attach_session(&sid).await?;
                let canonical = conn.uses_canonical_stock();
                let mut staged = Vec::with_capacity(files.len());
                for file in files {
                    let bytes = file.data(&directory).map_err(|e| crate::tr_format!("Could not stage {}: {e}", "无法暂存 {}：{e}", "無法暫存 {}：{e}", file.name))?;
                    if canonical {
                        // A canonical gateway stages an uploaded image or clip server-side and takes
                        // the handout path on the admission; it reads no other file kind from a client.
                        let Some(method) = canonical_upload(&file.media_type) else {
                            return Err(crate::tr_format!("This gateway accepts image (png, jpeg, gif, webp) and audio (wav, mp3) attachments only. Remove {}.", "此网关仅接受图片（png、jpeg、gif、webp）和音频（wav、mp3）附件。请移除 {}。", "此閘道僅接受圖片（png、jpeg、gif、webp）和音訊（wav、mp3）附件。請移除 {}。", file.name));
                        };
                        let upload = conn.request(method, json!({"session_id":params["session_id"],
                            "content_base64":STANDARD.encode(bytes), "filename":file.name})).await?;
                        let path = staged_image_path(&upload)?;
                        staged.push(json!({"path":path, "mime":upload["mime"].as_str().unwrap_or(&file.media_type)}));
                    } else {
                        // A polling gateway's contract declares no `attachments` key: the array
                        // would be dropped by the rewrite and the prompt would arrive without the
                        // image, so its staged reference goes into the prompt text.
                        let upload = conn.request("file.attach", json!({"session_id":params["session_id"],
                            "name":file.name, "data_url":format!("data:{};base64,{}", file.media_type, STANDARD.encode(bytes))})).await?;
                        append_polled_attachment(&mut params, &upload, &file.name);
                    }
                }
                set_staged_attachments(&mut params, staged);
            }
            if local { conn.submit_selected(&sid, params, &provider, &options, selection, explicit, text_only_endpoint.as_deref()).await }
            else {
                if conn.uses_canonical_stock() {
                    // The canonical gateway only streams `reasoning.delta` while the session's
                    // verbose reasoning mode is on; the reply's thinking pane reads it.
                    let _ = conn.request("config.set", json!({"session_id":params["session_id"],
                        "key":"show_reasoning","value":"1"})).await;
                }
                conn.request("prompt.submit", params).await
            }
        }.await;
                (id, result)
            },
            move |(id, result)| Message::Gateway(epoch, remote::Update::Submitted(id, result)),
        )
    }
}
