//! Check model capacity and audio support before committing to a route.
use super::*;

impl Session {
    pub(super) async fn fit_model_messages(
        &mut self,
        index: usize,
        provider: &Provider,
        messages: &mut Vec<Value>,
        tools: &[Value],
        budget: usize,
        replay: Option<&str>,
        events: &Sender<Event>,
        defer_commit: bool,
    ) -> Result<()> {
        let redact = self.settings.redact_secrets;
        if context::compress(
            &mut self.history,
            index,
            provider,
            budget,
            redact,
            &self.directory,
            self.optimization_plugin,
        )
        .await?
        {
            let entries = self.history.turns[index].entries.len();
            let mut earlier =
                provider::conversation_messages(&self.history, &self.directory, replay)?;
            let prefix = earlier
                .len()
                .checked_sub(entries + 1)
                .context("Missing history prefix")?;
            let current = messages
                .len()
                .checked_sub(entries)
                .context("Missing current turn")?;
            ensure!(prefix > 0 && current > 0, "Missing system instructions");
            earlier.truncate(prefix);
            // The current turn carries its original system snapshot and turn-local input.
            let current = messages.split_off(current);
            earlier[0] = std::mem::take(&mut messages[0]);
            if redact {
                privacy::redact_messages(&mut earlier);
            }
            earlier.extend(current);
            *messages = earlier;
            self.publish(events, defer_commit)?;
        }
        context::shorten_tool_results(messages, tools, budget);
        Ok(())
    }

    /// Whether any of these turns carries a clip this profile sends as audio.
    pub(super) fn sends_clip(&self, turns: std::ops::Range<usize>) -> bool {
        self.settings.audio_input != settings::AudioInput::Text
            && self.history.turns[turns]
                .iter()
                .any(|turn| turn.attachments.iter().any(Attachment::is_audio))
    }

    /// A clip attached to this message is never left out unannounced. Unless the profile chose
    /// text, the turn stops before any request when its route cannot take the clip.
    pub(super) async fn require_clip_route(&self, index: usize, provider: &Provider) -> Result<()> {
        if self.sends_clip(index..index + 1)
            && let Some(reason) = provider.audio_refusal().await
        {
            anyhow::bail!(
                "The attached audio was not sent: {reason}. Remove the clip or choose a model that accepts audio."
            );
        }
        Ok(())
    }

    /// Select and fit a replacement before publishing a route change. Only
    /// callers that have emitted no provider output may enter this stage.
    pub(super) async fn next_fallback(
        &mut self,
        index: usize,
        mut exhausted: anyhow::Error,
        failed: &Provider,
        fallbacks: &mut fallback::Chain,
        tried: &mut std::collections::HashSet<[u8; 32]>,
        request: FallbackRequest<'_>,
    ) -> Result<Provider> {
        let FallbackRequest {
            messages,
            advertised,
            request_size,
            replay,
            events,
            restricted,
        } = request;
        fallbacks.set_tools(!advertised.is_empty());
        fallbacks.set_images(messages_have_images(messages));
        fallbacks.set_pdf(provider::messages_have_pdf(messages));
        fallbacks.set_audio(fallback::sends_audio(failed, messages));
        tried.insert(failed.route_identity());
        let protected = failed.failed_credentials();
        while let Some(candidate) = fallbacks.next(&self.profile_root, tried).await {
            let next = candidate.protect_fallback(protected.clone());
            let route = next.continuation_route();
            if route.as_deref() != replay {
                provider::clear_replay(messages);
            }
            let budget = context::budget(&next, request_size).await;
            if request_size > budget {
                self.fit_model_messages(
                    index,
                    &next,
                    messages,
                    advertised,
                    budget,
                    route.as_deref(),
                    events,
                    restricted,
                )
                .await?;
                if context::estimate(messages, advertised) > budget {
                    exhausted = anyhow::anyhow!(
                        "The current turn exceeds the context budget for fallback model {}",
                        next.config().model
                    );
                    continue;
                }
            }
            return Ok(next);
        }
        Err(fallbacks.exhaustion_error(exhausted))
    }
}
