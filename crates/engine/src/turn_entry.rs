use super::*;

impl Session {
    pub async fn turn(
        &mut self,
        config: Config,
        prompt: String,
        events: Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.turn_with_attachments(config, prompt, Vec::new(), events, cancel)
            .await
    }
    pub async fn turn_with_attachments(
        &mut self,
        config: Config,
        prompt: String,
        attachments: Vec<Attachment>,
        events: Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.turn_with_options(
            config,
            models::GenerationOptions::default(),
            prompt,
            attachments,
            events,
            cancel,
        )
        .await
    }
    pub async fn turn_with_options(
        &mut self,
        config: Config,
        options: models::GenerationOptions,
        prompt: String,
        attachments: Vec<Attachment>,
        events: Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<()> {
        Box::pin(self.execute(
            config,
            options,
            prompt,
            attachments,
            events,
            cancel,
            true,
            TurnControls::default(),
        ))
        .await
    }

    /// The gateway commits the terminal snapshot and admission receipt together.
    pub async fn run_admitted_turn(
        &mut self,
        config: Config,
        options: models::GenerationOptions,
        prompt: String,
        attachments: Vec<Attachment>,
        events: Sender<Event>,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.run_controlled_turn(
            config,
            options,
            prompt,
            attachments,
            events,
            cancel,
            TurnControls::default(),
        )
        .await
    }

    pub async fn run_controlled_turn(
        &mut self,
        config: Config,
        options: models::GenerationOptions,
        prompt: String,
        attachments: Vec<Attachment>,
        events: Sender<Event>,
        cancel: CancellationToken,
        controls: TurnControls,
    ) -> Result<()> {
        Box::pin(self.execute(
            config,
            options,
            prompt,
            attachments,
            events,
            cancel,
            false,
            controls,
        ))
        .await
    }

    pub(super) async fn finish_tool(
        &mut self,
        index: usize,
        call: ToolCall,
        (approved, result, media, skill_read): (
            bool,
            String,
            Option<Value>,
            Option<managed_skills::SkillUse>,
        ),
        mcp: &mut [mcp::Mcp],
        allowed_skills: Option<&std::collections::BTreeSet<String>>,
        events: &Sender<Event>,
        defer_history: bool,
    ) -> Result<()> {
        hosted_effects::check()?;
        let (result, content) = if let Some(raw) = media {
            let transformed = plugin_hooks::after_tool_value(mcp, &call, raw).await;
            hosted_effects::check()?;
            if tool_media::has_media(&transformed) {
                match ToolContent::capture(&transformed, &self.directory, &self.settings) {
                    Ok((summary, content)) => (summary, Some(content)),
                    Err(error) => (
                        json!({"error":format!("Could not read tool media: {error}")}).to_string(),
                        None,
                    ),
                }
            } else {
                (
                    transformed
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| transformed.to_string()),
                    None,
                )
            }
        } else if approved {
            (
                plugin_hooks::after_tool_call(mcp, &call, result).await,
                None,
            )
        } else {
            (result, None)
        };
        let result = if call.name == "skills_list"
            && let Some(scope) = allowed_skills
        {
            let mut value =
                serde_json::from_str::<Value>(&result).unwrap_or_else(|_| json!({"skills":[]}));
            if let Some(skills) = value["skills"].as_array_mut() {
                skills.retain(|skill| skill["id"].as_str().is_some_and(|id| scope.contains(id)));
            }
            value.to_string()
        } else {
            result
        };
        let page = skill_page::bound_tool(&call.name, result, &self.settings);
        let mut result = match skill_read {
            Some(read) => record_delivered_skill_page(&self.profile_root, read, page)?,
            None => page,
        };
        if approved && let Some(hints) = self.tools.project_hints(&call.arguments) {
            result.push_str(&hints);
        }
        self.history.turns[index].entries.push(Entry::Tool {
            id: call.id,
            name: call.name,
            approved,
            result,
            content,
        });
        self.publish(events, defer_history)
    }

    pub(super) fn apply_corrections(
        &mut self,
        index: usize,
        controls: &TurnControls,
        pending: &mut Vec<TurnCorrection>,
        events: &Sender<Event>,
    ) -> Result<bool> {
        if let Some(receiver) = &controls.corrections {
            while let Ok(correction) = receiver.try_recv() {
                pending.push(correction);
            }
        }
        if pending.is_empty() {
            return Ok(false);
        }
        for correction in pending.drain(..) {
            let text = match correction {
                TurnCorrection::Steer(text) | TurnCorrection::Redirect(text) => text,
            };
            self.history.turns[index]
                .entries
                .push(Entry::User { text: text.clone() });
            events
                .try_send(Event::Correction { text })
                .context("Conversation window closed")?;
        }
        self.publish(events, controls.defer_history())?;
        Ok(true)
    }
}

impl Session {
    pub(super) fn channel_instructions(
        &self,
        channel_policy: Option<&ChannelTurnPolicy>,
        allow_tools: bool,
    ) -> Result<String> {
        let allowed_skills = channel_policy.and_then(|policy| policy.skills.as_ref());
        let selected_skill = channel_policy
            .and_then(|policy| policy.selected_skill.as_deref())
            .map(|name| {
                ensure!(
                    allow_tools
                        && self.settings.skill_tools
                        && allowed_skills.is_some_and(|scope| scope.contains(name)),
                    "This skill is unavailable for the channel"
                );
                channel_skill::read(&self.profile_root, &self.tools, name)
            })
            .transpose()?;
        Ok(channel_policy
            .and_then(|policy| policy.prompt.as_deref())
            .into_iter()
            .chain(selected_skill.as_deref())
            .collect::<Vec<_>>()
            .join("\n\n"))
    }

    pub(super) fn scoped_memory_tools(
        &self,
        scoped_memory: bool,
        selected: &settings::MemoryProvider,
    ) -> Vec<native_memory::MemoryTool> {
        if scoped_memory
            && *selected == settings::MemoryProvider::Reliquary
            && self.settings.memory_tool
        {
            let mut tools = self
                .native_query
                .as_ref()
                .map(|query| query.tools())
                .unwrap_or_default();
            if tools.contains(&native_memory::MemoryTool::Context) {
                tools.extend(native_memory::MemoryTool::context_tools(true));
            }
            tools
        } else {
            Vec::new()
        }
    }
}

pub(super) fn append_turn_context(
    messages: &mut [Value],
    entries: usize,
    text: &str,
) -> Result<()> {
    if text.is_empty() {
        return Ok(());
    }
    let start = messages
        .len()
        .checked_sub(entries + 1)
        .context("Missing current turn input")?;
    let input = &mut messages[start];
    ensure!(input["role"] == "user", "Invalid current turn input");
    match &mut input["content"] {
        Value::String(content) => content.push_str(text),
        Value::Array(parts) => parts.push(json!({"type":"text","text":text})),
        _ => bail!("Invalid current turn content"),
    }
    Ok(())
}
