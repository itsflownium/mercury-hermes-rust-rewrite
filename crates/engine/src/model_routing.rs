//! Check model capacity and audio support before committing to a route.
use super::*;

pub(super) struct FallbackRequest<'a> {
    pub(super) messages: &'a mut Vec<Value>,
    pub(super) advertised: &'a [Value],
    pub(super) request_size: usize,
    pub(super) replay: Option<&'a str>,
    pub(super) events: &'a Sender<Event>,
    pub(super) restricted: bool,
}

pub(super) fn needs_saved_native_route(
    options: &models::GenerationOptions,
    config: &Config,
) -> bool {
    options.api_protocol.is_none() && config.kind.uses_catalog_route()
}

pub(super) fn active_provider_route(provider: &Provider) -> inference::ProviderRoute {
    inference::ProviderRoute::new(
        provider.turn_config(),
        provider.options().provider_group.clone(),
    )
    .with_wire(provider.wire())
    .with_native(provider.options().native_route())
    .with_session(provider.options().session_id.clone())
}

impl Session {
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
