use super::*;

impl AdmissionOrigin<'_> {
    pub(super) fn client_turn(&self) -> Option<ClientTurn> {
        match self {
            Self::Chat { client_turn, .. } => client_turn.clone(),
            _ => None,
        }
    }

    // Decide once at admission. A merged prompt, replay or connector message cannot
    // turn into a paid plugin call by starting with the same text.
    pub(super) fn mixture(&self, text: &str, enabled: bool, files: bool, bot: bool, governed: bool) -> Result<bool, RpcError> {
        if !self.local_native() || !text.split_whitespace().next().is_some_and(|word| word.eq_ignore_ascii_case("/moa")) {
            return Ok(false);
        }
        if !enabled || files || bot || governed || self.client_turn().is_some() {
            return Err(RpcError::invalid("Mixtures require an enabled plugin and a text-only local owner chat"));
        }
        Ok(true)
    }

    /// A local-native desktop client captures draft blobs itself and
    /// submits full objects without gateway staging, so the staged
    /// digest fence does not apply to its Chat admissions; admission
    /// still integrity-checks those blobs (`validate_snapshot`), and
    /// the generation>1 exact-match fence below still applies. Every
    /// other Chat admission (remote canonical, HTTP login) and every
    /// Member admission remains fenced.
    pub(super) fn local_native(&self) -> bool {
        matches!(self, Self::Chat { local_native: true, .. })
    }

    /// The actor this admission belongs to. A producer class is never an operator:
    /// only an operator may settle its approvals or publish on its behalf.
    pub(super) fn actor(&self) -> EffectActor {
        match self {
            Self::Chat { actor, .. } => actor.clone(),
            Self::Member { actor, .. } => EffectActor::Member { account: EffectActor::account(actor.account()) },
            Self::Peer { admission, .. } => EffectActor::Peer { actor: admission.identity.actor.clone() },
            Self::Loop(_) => EffectActor::producer("scheduled"),
            Self::Background { client, .. } => client.map(Peer::effect_actor).unwrap_or_else(|| EffectActor::producer("delegated")),
            Self::Channel => EffectActor::producer("channel"),
            Self::Telegram => EffectActor::producer("telegram"),
        }
    }

    pub(super) fn check_route(&self, view: &View, hosted_rooms: bool) -> Result<(), RpcError> {
        let authority = &view.authority;
        let allowed = match self {
            Self::Chat { expected_route_generation, .. }
            | Self::Member { expected_route_generation, .. } => {
                authority.route.is_native()
                    && expected_route_generation.unwrap_or_else(initial_route_generation)
                        == authority.route.generation
            }
            Self::Peer { grant, .. } => {
                return authority.route.check_peer(grant, hosted_rooms).map_err(|error| {
                    if !grant.hosted_room && error.data["reason"] == "stale_route" {
                        stale_route(view)
                    } else {
                        error
                    }
                });
            }
            Self::Background { client: Some(peer), .. } => {
                peer.check_native_route(view)?;
                authority.allows_background()
            }
            Self::Loop(_) | Self::Background { .. } | Self::Channel | Self::Telegram => authority.allows_background(),
        };
        if allowed { Ok(()) } else { Err(stale_route(view)) }
    }
}
