//! Durable admission and ordered execution for a gateway-owned session.
mod channel_admission;
mod pending;
mod resume;

use super::*;
mod background;
mod batch;
mod group;
pub(crate) use background::Submitter;
pub(super) use batch::Claim;
mod receipt;
mod recovery;
use super::session_loop::{LoopMutation, LoopOccurrence, LoopState};
use crate::peer_routes::{
    PeerAdmission, PeerIdentity, PeerRouteGrant, RouteHandoff, SessionRoute,
    initial_route_generation, is_initial_route_generation,
};
use group::GroupMember;
pub(super) use receipt::Receipt;

enum QueueClaimSource<'a> {
    Connector,
    NativeWake(Option<&'a Peer>),
    Worker,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct ChannelExecution {
    pub tools: bool,
    pub interactive: bool,
    #[serde(skip)]
    pub model: Option<String>,
    #[serde(skip)]
    pub provider: Option<Config>,
    #[serde(skip)]
    pub provider_group: Option<String>,
    #[serde(skip)]
    pub model_route_pinned: bool,
    #[serde(skip)]
    pub policy: mercury_engine::ChannelTurnPolicy,
    #[serde(skip)]
    pub first_tool_feedback: Option<messaging::FirstToolFeedback>,
    #[serde(skip)]
    pub approval_context: Option<messaging::ToolApprovalContext>,
}

impl Receipt {
    /// The identity an effect of this turn is performed under.
    pub(super) fn effect_identity(&self, profile: &str, sid: &str) -> Option<EffectIdentity> {
        self.effect_actor().map(|actor| EffectIdentity {
            profile: profile.to_owned(),
            session: sid.to_owned(),
            workspace: self.workspace.clone(),
            actor: actor.clone(),
            execution_generation: self.generation,
            route_generation: Some(self.route_generation),
        })
    }

    pub(super) fn group_round_outcome(&self, running: bool) -> GroupRoundOutcome<'_> {
        let status = match self.status.as_str() {
            "queued" => "pending",
            "started" if running => "pending",
            "started" => "unknown",
            "terminal" => self.outcome.as_deref().unwrap_or("unknown"),
            status => status,
        };
        let error = self
            .result
            .as_ref()
            .and_then(|value| value["error"].as_str().or_else(|| value["reason"].as_str()));
        GroupRoundOutcome { status, error }
    }

    pub(super) fn bound_route(
        &self,
        home: &Path,
        mut current: Config,
    ) -> Result<mercury_engine::inference::ProviderRoute> {
        if let Some(endpoint) = &self.admitted_endpoint {
            current = endpoint.load(home, &current)?;
        } else if self.channel.is_none()
            && (self.options.provider_group.is_some()
                || current.kind == mercury_engine::ProviderKind::CliProxyApi)
        {
            anyhow::bail!(
                "The older admission has no saved provider binding. Select a provider and submit it again."
            );
        }
        current.model.clone_from(&self.model);
        Ok(mercury_engine::inference::ProviderRoute::new(
            current,
            self.options.provider_group.clone(),
        ))
    }

    pub(super) fn check_controller(&self, peer: &Peer) -> Result<(), RpcError> {
        self.check_actor(&peer.effect_actor())
    }

    pub(super) fn check_actor(&self, controller: &EffectActor) -> Result<(), RpcError> {
        let allowed = match self.effect_actor() {
            Some(actor) => actor.admit_controller(controller).is_ok(),
            None => matches!(controller, EffectActor::Operator { .. }),
        };
        if !allowed {
            return Err(RpcError::new(
                4403,
                "permission_denied",
                "This client cannot control that admission",
            ));
        }
        Ok(())
    }

    fn legacy_background_rpc(&self) -> bool {
        // Old RPCs and manual, unpinned cron runs shared the delegated actor.
        // Never recover a producer's key, a member's namespace or a group child.
        !self.internal_background
            && !self.unattended
            && self.model_route_pinned == Some(false)
            && self.group.as_ref().is_none_or(|group| group.first)
            && self.input_id.as_deref().is_some_and(|id| {
                !id.starts_with("cron:") && !id.starts_with("webhook:") && !id.starts_with("teams:")
            })
    }

    fn matches_submission(&self, candidate: &Receipt, local_background: bool) -> bool {
        // Replaying an id is not supervision: even an operator cannot adopt
        // somebody else's key. Pre-identity receipts are recoverable by the
        // profile owner or by the authenticated producer on its original route.
        let same_actor = match self.effect_actor() {
            // Older member requests used a shared producer actor. The complete
            // verified submitter must still match below, including the account.
            Some(EffectActor::Producer { class })
                if class == "delegated"
                    && !self.internal_background
                    && self.submitter.is_some()
                    && matches!(candidate.effect_actor(), Some(EffectActor::Member { .. })) =>
            {
                true
            }
            // Only the local owner retrying prompt.background can recover an
            // old RPC. Return the original receipt without changing its actor.
            Some(EffectActor::Producer { class })
                if class == "delegated"
                    && matches!(
                        candidate.effect_actor(),
                        Some(EffectActor::Operator { account: None })
                    )
                    && local_background =>
            {
                self.legacy_background_rpc()
            }
            Some(actor) => candidate.effect_actor() == Some(actor),
            None => {
                matches!(
                    candidate.effect_actor(),
                    None | Some(EffectActor::Operator { .. } | EffectActor::Producer { .. })
                ) || self.peer_admission.is_some()
                    && self.peer_admission == candidate.peer_admission
            }
        };
        if !same_actor {
            return false;
        }
        let text_matches = match self.original_text_digest {
            Some(original) => {
                ring::digest::digest(&ring::digest::SHA256, candidate.text.as_bytes()).as_ref()
                    == original
            }
            None => self.text == candidate.text,
        };
        let attachments_match = match self.rewound_attachments_digest {
            Some(original) => serde_json::to_vec(&candidate.attachments).is_ok_and(|bytes| {
                ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref() == original
            }),
            None => self.attachments == candidate.attachments,
        };
        // A replacement and a queued send are different deliveries of the same identity: replaying
        // one as the other would return the stored receipt as if the new delivery had been admitted.
        // `replacement` is the durable marker for that: `priority` is only the scheduling hint and
        // parking clears it, so a resumed replacement still replays under its own identity.
        text_matches
            && attachments_match
            && self.unattended == candidate.unattended
            && self.submitter == candidate.submitter
            && self.replacement == candidate.replacement
    }

    fn remember_original_text(&mut self) {
        if self.input_id.is_some() && self.original_text_digest.is_none() {
            let digest = ring::digest::digest(&ring::digest::SHA256, self.text.as_bytes());
            self.original_text_digest = Some(
                digest
                    .as_ref()
                    .try_into()
                    .expect("SHA-256 digest has 32 bytes"),
            );
        }
    }

    pub(super) fn replace_queued_text(&mut self, text: &str) {
        self.remember_original_text();
        self.text = text.to_owned();
    }

    /// `prompt.steer_queued` transfer: the queued admission leaves the
    /// queue terminally bound to the running claim's generation.
    pub(super) fn mark_steered(&mut self, generation: u64, epoch: u64) {
        self.status = "terminal".into();
        self.outcome = Some("steered".into());
        self.generation = generation;
        self.owner_epoch = Some(epoch);
    }

    pub(super) fn revert_steer(&mut self) {
        self.status = "queued".into();
        self.outcome = None;
        self.generation = 0;
        self.owner_epoch = None;
    }

    pub(super) fn redact_rewound_payload(&mut self) -> Result<()> {
        self.remember_original_text();
        if self.input_id.is_some() {
            let bytes = serde_json::to_vec(&self.attachments)?;
            let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
            self.rewound_attachments_digest = Some(
                digest
                    .as_ref()
                    .try_into()
                    .expect("SHA-256 digest has 32 bytes"),
            );
        }
        self.text.clear();
        self.attachments.clear();
        Ok(())
    }

    pub(super) fn value(
        &self,
        profile: &str,
        sid: &str,
        authority_epoch: u64,
        include_result: bool,
    ) -> Value {
        // The claim remains attributable to its original owner after recovery.
        // Earlier Rust records used epoch 1 and did not serialize it.
        let epoch = self
            .owner_epoch
            .or((self.generation > 0).then_some(1))
            .unwrap_or(authority_epoch);
        let mut result = json!({"admission_id":self.id,"ref":{"profile_id":profile,"session_id":sid},
            "sequence":self.sequence,"status":self.status,"outcome":self.outcome,
            "authority_epoch":epoch,"execution_generation":self.generation,"route_generation":self.route_generation});
        if let Some(occurrence) = &self.loop_occurrence {
            result["loop_occurrence"] = json!(occurrence);
        }
        if let Some(group) = &self.group {
            group.attribute(&mut result);
        }
        if include_result {
            result["result"] = json!(self.result);
            if let Some(delivery) = self.python_delivery {
                result["memory_delivery"] = json!(delivery);
            }
        }
        result
    }

    pub(super) fn peer_value(&self, profile: &str, sid: &str, authority_epoch: u64) -> Value {
        let mut receipt = self.value(profile, sid, authority_epoch, true);
        if let Some(peer) = &self.peer_admission {
            receipt["peer"] = json!(peer.identity);
            receipt["request_id"] = json!(peer.request_id);
        }
        receipt
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Authority {
    version: u32,
    pub(super) generation: u64,
    pub(super) receipts: VecDeque<Receipt>,
    #[serde(default)]
    pub(super) route: SessionRoute,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub(super) handoffs: VecDeque<RouteHandoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session_loop: Option<LoopState>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub(super) loop_mutations: VecDeque<LoopMutation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) source_rewinds: Vec<memory_capture::CommittedRewind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) source_moves: Vec<memory_move::MovedSource>,
    #[serde(default)]
    imported_queue: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) staged: BTreeMap<String, Attachment>,
    /// When each turn of a restored chat was sent, by turn index. A restore keeps no receipts, which
    /// belong to the gateway that admitted the work.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) restored_times: BTreeMap<usize, i64>,
}

impl Default for Authority {
    fn default() -> Self {
        Self {
            version: 1,
            generation: 0,
            receipts: VecDeque::new(),
            route: SessionRoute::default(),
            handoffs: VecDeque::new(),
            session_loop: None,
            loop_mutations: VecDeque::new(),
            source_rewinds: Vec::new(),
            source_moves: Vec::new(),
            imported_queue: false,
            staged: BTreeMap::new(),
            restored_times: BTreeMap::new(),
        }
    }
}

impl Authority {
    pub(super) fn recover(
        writer: &ConversationWriter,
        dir: &Path,
        settings: &Settings,
        relocated_from: Option<&Path>,
        turns: usize,
        hosted_rooms: bool,
    ) -> Result<Self> {
        let mut authority: Self = writer
            .authority()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        ensure!(
            authority.version == 1,
            "Unsupported gateway admission record"
        );
        let mut changed = authority.restore_queue_bindings(dir, settings, relocated_from);
        authority.generation = authority
            .generation
            .max(settings.execution_generation)
            .max(turns as u64);
        for receipt in &mut authority.receipts {
            if receipt.admitted_endpoint.is_none()
                && receipt.status != "terminal"
                && receipt.channel.is_none()
                && let Some(endpoint) = &settings.model_endpoint
            {
                receipt.admitted_endpoint = Some(endpoint.clone());
                changed = true;
            }
            // Older migration records stored an unverified desktop index in the committed slot.
            if receipt.admitted_ns == 0
                && receipt.turn_index.is_some()
                && receipt
                    .input_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("legacy-queue-v1-"))
                && (receipt.status == "unknown"
                    || receipt
                        .result
                        .as_ref()
                        .is_some_and(|v| v["unknown_execution"] == true))
            {
                receipt.legacy_turn_hint = receipt.turn_index.take();
                changed = true;
            }
            if receipt.status == "started" {
                receipt.status = "unknown".into();
                changed = true;
            }
        }
        changed |= authority.cancel_unavailable_hosted_queue(hosted_rooms);
        if let Some(state) = authority.session_loop.as_mut()
            && let Some(occurrence) = state.active.clone()
            && authority.receipts.iter().any(|receipt| {
                receipt.status == "unknown" && receipt.loop_occurrence.as_ref() == Some(&occurrence)
            })
        {
            state.settle(
                &occurrence,
                "unknown",
                "",
                None,
                chrono::Utc::now().timestamp_millis(),
            );
            changed = true;
        }
        if !authority.imported_queue && authority.allows_background() {
            match fs::read(dir.join("queued-prompts.json")) {
                Ok(bytes) => {
                    authority.import_legacy(serde_json::from_slice(&bytes)?, settings, dir)?;
                    authority.imported_queue = true;
                    changed = true;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if changed {
            authority.persist(writer, None)?;
        }
        Ok(authority)
    }

    fn import_legacy(&mut self, queue: LegacyQueue, settings: &Settings, dir: &Path) -> Result<()> {
        let pending = queue
            .in_flight
            .into_iter()
            .map(|claim| (claim.entry, Some(claim.turn_index)))
            .chain(queue.entries.into_iter().map(|entry| (entry, None)));
        for (entry, turn_index) in pending {
            Attachment::validate_set(&entry.attachments)?;
            self.receipts.push_back(Receipt {
                loop_occurrence: None,
                id: new_id(),
                input_id: Some(format!("legacy-queue-v1-{}", entry.id)),
                priority: false,
                replacement: false,
                sequence: self.receipts.len() as u64 + 1,
                text: entry.text,
                original_text_digest: None,
                attachments: entry.attachments,
                rewound_attachments_digest: None,
                options: settings.generation_options.clone(),
                model: settings.model.clone().unwrap_or_default(),
                admitted_endpoint: settings.model_endpoint.clone(),
                generation: if turn_index.is_some() {
                    self.generation
                } else {
                    0
                },
                route_generation: self.route.generation,
                peer_admission: None,
                client_turn: None,
                owner_epoch: turn_index.is_some().then_some(1),
                status: if turn_index.is_some() {
                    "unknown"
                } else {
                    "parked"
                }
                .into(),
                outcome: None,
                result: None,
                turn_index: None,
                legacy_turn_hint: turn_index,
                admitted_ns: 0,
                committed_ns: None,
                python_selection: None,
                python_delivery: None,
                unattended: false,
                internal_background: false,
                model_route_pinned: None,
                channel: None,
                ordinary_chat: false,
                member_turn: None,
                verified_login: None,
                governed_memory: None,
                capture: None,
                memory_retention: None,
                group: None,
                submitter: None,
                delegated_by: None,
                actor: Some(EffectActor::producer("legacy-queue")),
                workspace: settings
                    .cwd
                    .as_ref()
                    .map(|cwd| cwd.to_string_lossy().into_owned()),
                private_workspace: settings.private_workspace(dir),
            });
        }
        Ok(())
    }

    pub(super) fn pending(&self, profile: &str, sid: &str, authority_epoch: u64) -> Value {
        json!(
            self.receipts
                .iter()
                .filter(|item| item.status != "terminal")
                .map(|item| {
                    let mut row = item.value(profile, sid, authority_epoch, false);
                    row["text"] = json!(item.text);
                    row["turn_index"] = json!(item.turn_index);
                    if let Some(hint) = item.legacy_turn_hint {
                        row["legacy_turn_index"] = json!(hint);
                    }
                    row["model"] = json!(item.model);
                    row["attachments"] = json!(item.attachments);
                    row["submission_id"] = json!(item.input_id);
                    row
                })
                .collect::<Vec<_>>()
        )
    }

    pub(super) fn implicit_group_round(&self, active: Option<&str>) -> Option<&str> {
        let receipt = match active {
            Some(id) => self.receipts.iter().find(|receipt| receipt.id == id),
            // A parked or unknown head blocks the queue; do not skip it.
            None => self
                .next_receipt()
                .filter(|receipt| receipt.status == "queued"),
        }?;
        receipt.group.as_ref().map(|group| group.round.as_str())
    }

    /// Both the round outcome and the reconnect roster cover the contiguous
    /// admissions starting at the root. A child ID never selects a partial round.
    pub(super) fn round_receipts<'a>(
        &'a self,
        round: &'a str,
    ) -> impl Iterator<Item = &'a Receipt> {
        self.receipts
            .iter()
            .skip_while(move |receipt| receipt.id != round)
            .take_while(move |receipt| {
                receipt
                    .group
                    .as_ref()
                    .is_some_and(|group| group.round == round)
            })
    }

    pub(super) fn group_round<'a>(
        &'a self,
        round: &'a str,
        running: bool,
    ) -> Option<GroupRoundOutcome<'a>> {
        let mut members = self.round_receipts(round).peekable();
        members.peek()?;
        // Use the first unfinished or unsuccessful member, not the last receipt:
        // a failure can cancel several later members in the same commit.
        Some(
            members
                .find(|member| member.outcome.as_deref() != Some("complete"))
                .map_or(
                    GroupRoundOutcome {
                        status: "complete",
                        error: None,
                    },
                    |member| member.group_round_outcome(running),
                ),
        )
    }

    pub(super) fn persist(
        &self,
        writer: &ConversationWriter,
        history: Option<&History>,
    ) -> Result<()> {
        writer.commit(history, &serde_json::to_value(self)?)
    }

    pub(super) fn persist_checked(
        &self,
        writer: &ConversationWriter,
        history: &History,
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        writer.commit_checked(Some(history), &serde_json::to_value(self)?, check)
    }

    pub(super) fn cancel_queued_loop_occurrences(&mut self, loop_id: &str) -> bool {
        let mut cancelled = false;
        for receipt in &mut self.receipts {
            if matches!(receipt.status.as_str(), "queued" | "parked")
                && receipt
                    .loop_occurrence
                    .as_ref()
                    .is_some_and(|tick| tick.loop_id == loop_id)
            {
                receipt.status = "terminal".into();
                receipt.outcome = Some("cancelled".into());
                receipt.result = Some(
                    json!({"status":"cancelled","reason":"Loop was paused, stopped, or replaced"}),
                );
                cancelled = true;
            }
        }
        cancelled
    }

    /// Rewrites the prompt of a goal wakeup that has not started, so it carries
    /// the criteria as they are now rather than when it was queued.
    pub(super) fn refresh_queued_loop_prompts(&mut self) {
        let Some(state) = &self.session_loop else {
            return;
        };
        for receipt in &mut self.receipts {
            if let Some(occurrence) = receipt.loop_occurrence.as_ref()
                && occurrence.loop_id == state.id
                && matches!(receipt.status.as_str(), "queued" | "parked")
            {
                receipt.text = state.wake_prompt(occurrence);
            }
        }
    }

    /// A replacement admitted while a parked row waited claimed a slot that row holds. Once the
    /// row returns to the queue it keeps its place ahead of the replacement, so the replacement
    /// loses that claim; it still carries `replacement`, so it never joins a batch either way.
    fn release_parked_claims(next: &mut Authority, resumed: usize) {
        for later in next.receipts.iter_mut().skip(resumed + 1) {
            later.priority = false;
        }
    }

    pub(super) fn park_queued(&mut self) {
        for receipt in self
            .receipts
            .iter_mut()
            .filter(|receipt| receipt.status == "queued")
        {
            receipt.status = "parked".into();
            // Parking suspends the queue the replacement claimed its slot against, so the claim
            // does not survive the resume: the resumed queue runs in admission order again.
            receipt.priority = false;
        }
    }

    pub(super) fn cancel_group(&mut self, round: &str) {
        for receipt in &mut self.receipts {
            if receipt.status == "queued"
                && receipt
                    .group
                    .as_ref()
                    .is_some_and(|group| group.round == round)
            {
                receipt.status = "terminal".into();
                receipt.outcome = Some("cancelled".into());
                receipt.result = Some(
                    json!({"status":"cancelled","reason":"A prior group member did not complete"}),
                );
            }
        }
    }

    pub(super) fn allows_background(&self) -> bool {
        self.route.is_native() && is_initial_route_generation(&self.route.generation)
    }

    pub(super) fn cancel_unavailable_hosted_queue(&mut self, hosted_rooms: bool) -> bool {
        let Err(error) = self.route.check_hosted_execution(hosted_rooms) else {
            return false;
        };
        let mut changed = false;
        for receipt in &mut self.receipts {
            if matches!(receipt.status.as_str(), "queued" | "parked") {
                receipt.status = "terminal".into();
                receipt.outcome = Some("cancelled".into());
                receipt.result = Some(json!({"status":"cancelled","reason":error.data["reason"]}));
                changed = true;
            }
        }
        changed
    }

    pub(super) fn peer_receipt(&self, admission: &PeerAdmission) -> Option<&Receipt> {
        self.receipts.iter().find(|receipt| {
            receipt.peer_admission.as_ref() == Some(admission)
                && receipt.group.as_ref().is_none_or(|member| member.first)
        })
    }

    // Admission and a deferred FIFO claim can straddle a new delegation.
    fn loop_ready(&self, session: &LiveSession) -> bool {
        self.session_loop
            .as_ref()
            .is_some_and(|state| !state.waiting_for_child(session))
    }

    /// Start the FIFO head and the compatible queued prefix behind it as one execution,
    /// at one generation, in one durable write. `allow_loop` is answered once, for a
    /// scheduled head only; a loop wake is never batched with anything else.
    /// A stale workspace returns the blocked index without consuming a generation.
    fn claim(
        &mut self,
        turns: usize,
        authority_epoch: u64,
        hosted_rooms: bool,
        settings: &Settings,
        drain: bool,
        allow_loop: impl FnOnce() -> bool,
        admits: &dyn Fn(&Receipt) -> bool,
    ) -> Result<Option<Claim>, usize> {
        if self.route.check_hosted_execution(hosted_rooms).is_err() {
            return Ok(None);
        }
        let allows_scheduled_work = self.allows_background();
        let Some(head_index) = self.next_execution() else {
            return Ok(None);
        };
        let head = &self.receipts[head_index];
        if head.status != "queued"
            || !self.route.matches_receipt(head)
            || (head.loop_occurrence.is_some() && (!allows_scheduled_work || !allow_loop()))
        {
            return Ok(None);
        }
        if !head.matches_workspace(settings.cwd.as_deref()) {
            return Err(head_index);
        }
        // A submitter's permission is rechecked at claim time, not only at admission.
        if !admits(head) {
            return Ok(None);
        }
        // An interrupting admission is a whole execution of its own: the turn it replaced
        // stopped for it, and the waiting batch drains unchanged afterwards.
        let plan = if drain && !head.priority && !head.replacement {
            self.drain_plan(head_index, admits)
        } else {
            vec![head_index]
        };
        Ok(Some(self.start_execution(&plan, turns, authority_epoch)))
    }

    pub(super) fn next_receipt(&self) -> Option<&Receipt> {
        self.receipts.get(self.next_execution()?)
    }

    /// The admission the next execution starts. An interrupting send takes the slot ahead
    /// of older queued work; every other case leaves the first unfinished admission where
    /// it is, so a parked or unknown head still blocks the queue instead of being skipped.
    ///
    /// A replacement that a lost worker left unresolved keeps that slot even when it was
    /// stored behind older rows, because the waiting batch must not run in the place it
    /// took before a client resolves it. Parking is a deliberate suspension and keeps the
    /// old behaviour: `park_queued` parks the queue with it.
    fn next_execution(&self) -> Option<usize> {
        if let Some(unresolved) = self
            .receipts
            .iter()
            .position(|item| item.priority && item.status == "unknown")
        {
            return Some(unresolved);
        }
        let first = self
            .receipts
            .iter()
            .position(|item| item.status != "terminal")?;
        if self.receipts[first].status != "queued" {
            return Some(first);
        }
        self.receipts
            .iter()
            .position(|item| item.priority && item.status == "queued")
            .or(Some(first))
    }
}

pub(super) fn stale_workspace(view: &View) -> RpcError {
    RpcError::fenced(
        Refusal::StaleWorkspace.reason(),
        Refusal::StaleWorkspace.message(),
        view,
    )
}

#[derive(Deserialize)]
struct LegacyQueue {
    entries: Vec<LegacyEntry>,
    in_flight: Option<LegacyClaim>,
}
#[derive(Deserialize)]
struct LegacyClaim {
    entry: LegacyEntry,
    turn_index: usize,
}
#[derive(Deserialize)]
struct LegacyEntry {
    id: u64,
    text: String,
    #[serde(default)]
    attachments: Vec<Attachment>,
}

enum AdmissionOrigin<'a> {
    Loop(LoopOccurrence),
    Chat {
        login: Option<auth::mercury::VerifiedLogin>,
        expected_route_generation: Option<u64>,
        actor: EffectActor,
        local_native: bool,
        client_turn: Option<ClientTurn>,
    },
    Member {
        actor: teams::MemberTurn,
        login: auth::mercury::VerifiedLogin,
        expected_route_generation: Option<u64>,
    },
    Background {
        unattended: bool,
        scheduled_route: Option<&'a provider_catalog::Selection>,
        submitter: Option<Submitter>,
        client: Option<&'a Peer>,
    },
    Channel,
    Telegram,
    Peer {
        admission: PeerAdmission,
        grant: PeerRouteGrant,
    },
}

impl AdmissionOrigin<'_> {
    fn client_turn(&self) -> Option<ClientTurn> {
        match self {
            Self::Chat { client_turn, .. } => client_turn.clone(),
            _ => None,
        }
    }

    /// A local-native desktop client captures draft blobs itself and
    /// submits full objects without gateway staging, so the staged
    /// digest fence does not apply to its Chat admissions; admission
    /// still integrity-checks those blobs (`validate_snapshot`), and
    /// the generation>1 exact-match fence below still applies. Every
    /// other Chat admission (remote canonical, HTTP login) and every
    /// Member admission remains fenced.
    fn local_native(&self) -> bool {
        matches!(
            self,
            Self::Chat {
                local_native: true,
                ..
            }
        )
    }

    /// The actor this admission belongs to. A producer class is never an operator:
    /// only an operator may settle its approvals or publish on its behalf.
    fn actor(&self) -> EffectActor {
        match self {
            Self::Chat { actor, .. } => actor.clone(),
            Self::Member { actor, .. } => EffectActor::Member {
                account: EffectActor::account(actor.account()),
            },
            Self::Peer { admission, .. } => EffectActor::Peer {
                actor: admission.identity.actor.clone(),
            },
            Self::Loop(_) => EffectActor::producer("scheduled"),
            Self::Background { client, .. } => client
                .map(Peer::effect_actor)
                .unwrap_or_else(|| EffectActor::producer("delegated")),
            Self::Channel => EffectActor::producer("channel"),
            Self::Telegram => EffectActor::producer("telegram"),
        }
    }

    fn check_route(&self, view: &View, hosted_rooms: bool) -> Result<(), RpcError> {
        let authority = &view.authority;
        let allowed = match self {
            Self::Chat {
                expected_route_generation,
                ..
            }
            | Self::Member {
                expected_route_generation,
                ..
            } => {
                authority.route.is_native()
                    && expected_route_generation.unwrap_or_else(initial_route_generation)
                        == authority.route.generation
            }
            Self::Peer { grant, .. } => {
                return authority
                    .route
                    .check_peer(grant, hosted_rooms)
                    .map_err(|error| {
                        if !grant.hosted_room && error.data["reason"] == "stale_route" {
                            stale_route(view)
                        } else {
                            error
                        }
                    });
            }
            Self::Background {
                client: Some(peer), ..
            } => {
                peer.check_native_route(view)?;
                authority.allows_background()
            }
            Self::Loop(_) | Self::Background { .. } | Self::Channel | Self::Telegram => {
                authority.allows_background()
            }
        };
        if allowed {
            Ok(())
        } else {
            Err(stale_route(view))
        }
    }
}

pub(super) fn require_attachment_route(view: &View, expected: u64) -> Result<(), RpcError> {
    if !view.authority.route.is_native() || view.authority.route.generation != expected {
        return Err(stale_route(view));
    }
    Ok(())
}

pub(super) fn stale_route(view: &View) -> RpcError {
    let mut error = RpcError::fenced(
        "stale_route",
        "The session route changed; refresh before submitting work",
        view,
    );
    error.data["route_generation"] = json!(view.authority.route.generation);
    error
}

struct SubmissionFence {
    instance: String,
    revision: u64,
    generation: u64,
}

// Hold both locks through publication, releasing the members before the group.
#[derive(Default)]
struct RosterGuards {
    _bots: Vec<OwnedRwLockReadGuard<()>>,
    _group: Option<OwnedRwLockReadGuard<()>>,
}

/// The staged-set refusal for one candidate, shared by `file.attach` and
/// the `image.*` verbs: re-staging the identical snapshot is a no-op, a
/// new snapshot must fit the part count and the combined size. Callers
/// check the previewed (not yet captured) attachment so a refusal writes
/// no blob. Sums saturate: persisted entries are client-shaped data.
pub(super) fn staged_cap_error(
    staged: &BTreeMap<String, Attachment>,
    key: &str,
    attachment: &Attachment,
) -> Option<RpcError> {
    // Duplicate detection is keyed by the digest path (the staged-map
    // key, which is the snapshot path for this digest), not by full
    // snapshot equality: re-staging the same bytes under a different
    // name replaces that entry in place, adds no part and no bytes,
    // so it passes before the cap checks even at a cap.
    if staged.contains_key(key)
        || staged
            .values()
            .any(|entry| entry.content_digest() == attachment.content_digest())
    {
        return None;
    }
    if staged.len() >= mercury_engine::MAX_ATTACHMENTS {
        return Some(RpcError::invalid(format!(
            "too many staged attachments (cap is {}); detach one first",
            mercury_engine::MAX_ATTACHMENTS
        )));
    }
    let staged_bytes = staged.values().fold(0usize, |total, entry| {
        total.saturating_add(entry.byte_len())
    });
    if staged_bytes.saturating_add(attachment.byte_len())
        > mercury_engine::MAX_ATTACHMENT_TOTAL_BYTES
    {
        return Some(RpcError::invalid(format!(
            "staged attachments exceed the {} MiB combined limit; detach one first",
            mercury_engine::MAX_ATTACHMENT_TOTAL_BYTES / (1024 * 1024)
        )));
    }
    None
}

impl Shared {
    pub(super) async fn submit_http(
        self: &Arc<Self>,
        params: &Value,
        login: Option<auth::mercury::VerifiedLogin>,
    ) -> RpcResult {
        required_string(params, "submission_id")?;
        reject_options(params, &["client_mcp"])?;
        self.submit_chat(params, None, login, None).await
    }

    pub(super) async fn submit_chat(
        self: &Arc<Self>,
        params: &Value,
        peer: Option<&Peer>,
        login: Option<auth::mercury::VerifiedLogin>,
        client_turn: Option<ClientTurn>,
    ) -> RpcResult {
        reject_options(
            params,
            &[
                "api_text",
                "model_override",
                "turn_author",
                "voice_context",
                "voice_turn",
                "truncate_before_row_id",
                "truncate_before_user_ordinal",
                "truncate_before_message_id",
                "confirm_truncate",
                "display_kind",
            ],
        )?;
        let text = required_string(params, "text")?.trim().to_owned();
        let expected_route_generation = params
            .get("expected_route_generation")
            .map(|value| {
                value
                    .as_u64()
                    .filter(|generation| *generation > 0)
                    .ok_or_else(|| {
                        RpcError::invalid("expected_route_generation must be a positive integer")
                    })
            })
            .transpose()?;
        let session = match peer {
            Some(peer) => self.attached(params, peer).await?,
            None => self.resolve(params).await?,
        };
        // The dispatch peer's local-native grant (a private local
        // control-socket ticket) marks the trusted desktop client,
        // whose draft blobs are captured client-side and submitted as
        // full objects with no gateway staging. Members never qualify,
        // and the HTTP-login path (no peer) never qualifies either.
        let local_native = peer.is_some_and(|peer| peer.local_native && peer.member.is_none());
        let mut attachments = Vec::new();
        {
            let view = lock(&session.view);
            if let Some(raw) = params.get("attachments").filter(|v| !v.is_null()) {
                for item in raw
                    .as_array()
                    .ok_or_else(|| RpcError::invalid("attachments must be an array"))?
                {
                    let attachment = if let Some(path) = item["path"].as_str() {
                        let staged = view.authority.staged.get(path).ok_or_else(|| {
                            RpcError::invalid("File was not staged in this session")
                        })?;
                        if item["mime"]
                            .as_str()
                            .is_some_and(|mime| mime != staged.media_type)
                        {
                            return Err(RpcError::invalid("Mismatched attachment type"));
                        }
                        staged.clone()
                    } else {
                        let attachment: Attachment = serde_json::from_value(item.clone())
                            .map_err(|e| RpcError::invalid(e.to_string()))?;
                        // A forged full object must not resurrect a detached
                        // attachment of any type (its blob lingers until
                        // overwritten): for every peer except a local-native
                        // one, items without `path` must match a currently
                        // staged snapshot by digest and size. The local
                        // desktop client instead captures draft blobs
                        // itself (no gateway staging; restaging exists only
                        // on its remote branch) and submits them as full
                        // objects, so that flow passes here and admission
                        // integrity-checks the blobs instead. Members,
                        // remote canonical peers, and HTTP-login submits
                        // remain fenced here, and the route-generation>1
                        // admission below still requires an exact staged
                        // match for everyone.
                        if !local_native
                            && !view.authority.staged.values().any(|staged| {
                                staged.content_digest() == attachment.content_digest()
                                    && staged.byte_len() == attachment.byte_len()
                            })
                        {
                            return Err(RpcError::invalid("File was not staged in this session"));
                        }
                        attachment
                    };
                    attachments.push(attachment);
                }
            }
            // Stock composers send ordinary files as standalone @file lines
            // and also send explicit {path,mime} references for images.
            for path in text
                .lines()
                .filter_map(|line| line.trim().strip_prefix("@file:"))
            {
                if let Some(staged) = view.authority.staged.get(path)
                    && !attachments.contains(staged)
                {
                    attachments.push(staged.clone());
                }
            }
        }
        let member = peer.and_then(|peer| peer.member);
        if let Some(actor) = member
            && !attachments.is_empty()
        {
            let summary = lock(&session.summary).clone();
            self.authorize_member_session(&actor, &summary, &["use_session", "attach_files"])?;
            let view = lock(&session.view);
            if attachments.iter().any(|attachment| {
                !view
                    .authority
                    .staged
                    .values()
                    .any(|staged| staged == attachment)
            }) {
                return Err(RpcError::invalid(
                    "A member attachment must be staged in this conversation",
                ));
            }
        }
        Attachment::validate_set(&attachments).map_err(|e| RpcError::invalid(e.to_string()))?;
        if (text.is_empty() && attachments.is_empty()) || text.len() > MAX_PROMPT_BYTES {
            return Err(RpcError::invalid(
                "Enter a message or a staged attachment within the prompt limit",
            ));
        }
        let input = optional_string(params, "submission_id")?
            .or(optional_string(params, "input_id")?)
            .map(str::to_owned);
        if matches!(&input,Some(s) if s.is_empty() || s.len()>256) {
            return Err(RpcError::invalid(
                "submission identity must contain 1-256 bytes",
            ));
        }
        let queue = params["queued"].as_bool().unwrap_or(false);
        // An interrupting send names the running admission it replaces: it is admitted beside
        // that turn and is never one more member of the waiting batch.
        let canonical = peer.is_none_or(|peer| peer.canonical);
        let interrupt = super::turn_control::Interrupting::parse(params, queue, canonical)?;
        if queue && !canonical {
            return Err(RpcError::unsupported(
                "Queueing requires the native gateway protocol",
            ));
        }
        if let Some(peer) = peer
            && !peer.canonical
        {
            let sid = required_string(params, "session_id")?;
            let sessions = self.sessions.lock().await;
            if !sessions
                .get(sid)
                .is_some_and(|live| Arc::ptr_eq(live, &session))
            {
                return Err(RpcError::new(
                    4004,
                    "not_found",
                    "The live session was removed",
                ));
            }
            peer.subscribe(&session, sid);
        }
        let fence = if let Some(instance) = params.get("expected_instance_id") {
            Some(SubmissionFence {
                instance: instance
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RpcError::invalid("Invalid expected_instance_id"))?
                    .into(),
                revision: params["expected_revision"]
                    .as_u64()
                    .ok_or_else(|| RpcError::invalid("expected_revision is required"))?,
                generation: params["expected_generation"]
                    .as_u64()
                    .ok_or_else(|| RpcError::invalid("expected_generation is required"))?,
            })
        } else {
            None
        };
        let expected_route_generation = peer
            .and_then(Peer::native_route_generation)
            .or(expected_route_generation);
        let origin = if let Some(actor) = member {
            let login = login.ok_or_else(teams::denied)?;
            let summary = lock(&session.summary).clone();
            let actor = self.member_turn_at_admission(
                &actor,
                login.identity().clone(),
                &summary,
                !attachments.is_empty(),
            )?;
            AdmissionOrigin::Member {
                actor,
                login,
                expected_route_generation,
            }
        } else {
            let actor = peer.map(Peer::effect_actor).unwrap_or_else(|| {
                EffectActor::operator(
                    login
                        .as_ref()
                        .map(|login| EffectActor::account(login.identity())),
                )
            });
            AdmissionOrigin::Chat {
                login,
                expected_route_generation,
                actor,
                local_native,
                client_turn,
            }
        };
        // Check the stop after capturing the member revision that publication fences.
        interrupt.authorize(self, peer, params)?;
        let input = member
            .zip(input.as_deref())
            .map_or(input.clone(), |(actor, id)| {
                Some(format!("teams:{}:{id}", actor.member()))
            });
        let receipt = self
            .admit(
                session,
                text,
                attachments,
                input,
                queue,
                &interrupt,
                origin,
                fence,
            )
            .await?;
        if canonical {
            Ok(receipt)
        } else {
            Ok(json!({"status":"streaming","admission_id":receipt["admission_id"]}))
        }
    }

    /// Atomically publish a completed producer turn and its source identity.
    /// Returns false when the conversation is busy. The callback persists the
    /// destination before the result is written. A matching committed result
    /// remains recoverable after handoff without repeating the callback.
    pub(crate) fn try_publish_background_turn(
        &self,
        session: &LiveSession,
        source: &str,
        turn: &mercury_engine::Turn,
        before_publish: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        // Read the workspace before taking the view: `info`/`snapshot` hold settings
        // while waiting for view, so a publish must never take them the other way round.
        let workspace = lock(&session.settings)
            .cwd
            .as_ref()
            .map(|cwd| cwd.to_string_lossy().into_owned());
        let mut view = lock(&session.view);
        let owns_route = view.authority.allows_background();
        let producer = EffectActor::producer(source);
        let source = format!("producer-result:{source}");
        let payload = serde_json::to_value(turn)?;
        if let Some(existing) = view
            .authority
            .receipts
            .iter()
            .find(|r| r.input_id.as_deref() == Some(&source))
        {
            ensure!(
                existing.status == "terminal"
                    && existing.outcome.as_deref() == Some("published")
                    && existing.result.as_ref() == Some(&payload),
                "Producer identity reused for another result"
            );
            if owns_route {
                before_publish()?;
            }
            return Ok(true);
        }
        if !owns_route {
            return Err(crate::peer_routes::BackgroundRouteChanged.into());
        }
        if view.running
            || view
                .authority
                .receipts
                .iter()
                .any(|r| r.status != "terminal")
        {
            return Ok(false);
        }
        let Ok(mut engine) = session.engine.try_lock() else {
            return Ok(false);
        };
        before_publish()?;
        let mut history = view.history.clone();
        let turn_index = history.turns.len();
        history.turns.push(turn.clone());
        let mut authority = view.authority.clone();
        authority.generation += 1;
        authority.receipts.push_back(Receipt {
            loop_occurrence: None,
            id: new_id(),
            input_id: Some(source),
            text: turn.prompt.clone(),
            priority: false,
            replacement: false,
            original_text_digest: None,
            attachments: turn.attachments.clone(),
            rewound_attachments_digest: None,
            model: turn.model.clone(),
            options: GenerationOptions::default(),
            admitted_endpoint: None,
            sequence: authority.receipts.len() as u64 + 1,
            generation: authority.generation,
            owner_epoch: Some(self.authority_epoch),
            status: "terminal".into(),
            outcome: Some("published".into()),
            route_generation: authority.route.generation,
            peer_admission: None,
            client_turn: None,
            result: Some(payload),
            turn_index: Some(turn_index),
            admitted_ns: chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
            unattended: true,
            model_route_pinned: None,
            channel: None,
            committed_ns: None,
            python_selection: None,
            python_delivery: None,
            internal_background: false,
            capture: None,
            memory_retention: None,
            ordinary_chat: false,
            legacy_turn_hint: None,
            group: None,
            member_turn: None,
            verified_login: None,
            governed_memory: None,
            actor: Some(producer),
            workspace,
            private_workspace: false,
            submitter: None,
            delegated_by: None,
        });
        authority.persist(&session.writer, Some(&history))?;
        engine.accept_committed_history(history.clone());
        view.history = history;
        view.generation = authority.generation;
        view.revision += 1;
        view.authority = authority;
        Ok(true)
    }

    async fn lock_admission_roster(
        &self,
        summary: &SessionSummary,
        missing_bot: &'static str,
    ) -> Result<RosterGuards, RpcError> {
        let Some(owner) = &summary.bot else {
            return Ok(RosterGuards::default());
        };
        // Lock the group key before looking up its members so edits and
        // deletion cannot race a new admission or a parked one resuming.
        let (group, bots) = if owner.starts_with("group:") {
            let guard = self.bot_read_guard(owner).await;
            let names = self
                .library
                .groups()
                .map_err(RpcError::internal)?
                .into_iter()
                .find(|group| group.id == owner.trim_start_matches("group:"))
                .map(|group| group.members)
                .unwrap_or_default();
            (Some(guard), self.bot_read_guards(&names).await)
        } else {
            (None, vec![self.bot_read_guard(owner).await])
        };
        let registered = self
            .library
            .session(&summary.id)
            .ok()
            .filter(|current| current.bot == summary.bot)
            .and_then(|current| self.library.active_roster_audience(&current).ok().flatten());
        if registered.is_none() {
            return Err(RpcError::new(
                4004,
                "not_found",
                "The roster chat is no longer active",
            ));
        }
        if group.is_none()
            && !self
                .library
                .bots()
                .map_err(RpcError::internal)?
                .iter()
                .any(|bot| &bot.name == owner)
        {
            return Err(RpcError::new(4004, "not_found", missing_bot));
        }
        Ok(RosterGuards {
            _bots: bots,
            _group: group,
        })
    }

    async fn admit(
        self: &Arc<Self>,
        session: Arc<LiveSession>,
        text: String,
        attachments: Vec<Attachment>,
        input: Option<String>,
        queue: bool,
        interrupt: &super::turn_control::Interrupting,
        origin: AdmissionOrigin<'_>,
        fence: Option<SubmissionFence>,
    ) -> RpcResult {
        let waiting = mercury_operations::admission();
        let admission_span = mercury_operations::Span::new(mercury_operations::Phase::Admission);
        let channel = matches!(origin, AdmissionOrigin::Channel);
        let telegram = matches!(origin, AdmissionOrigin::Telegram);
        let (session_is_channel, session_is_telegram) = {
            let settings = lock(&session.settings);
            (
                settings.channel_route.is_some(),
                settings.is_telegram_session(),
            )
        };
        if channel != session_is_channel {
            return Err(RpcError::invalid(
                "This channel conversation accepts messages through its owning adapter",
            ));
        }
        if telegram != session_is_telegram {
            return Err(RpcError::invalid(
                "Telegram conversations only accept messages from their connector",
            ));
        }
        let summary = lock(&session.summary).clone();
        let _roster = self
            .lock_admission_roster(&summary, "This bot no longer exists")
            .await?;
        let sid = summary.id.clone();
        let config = lock(&session.config).clone();
        let (accepts_profile_memory, workspace) = {
            let settings = lock(&session.settings);
            (
                settings.accepts_profile_memory(),
                settings
                    .cwd
                    .as_ref()
                    .map(|cwd| cwd.to_string_lossy().into_owned()),
            )
        };
        let (member_turn, verified_login) = match &origin {
            AdmissionOrigin::Chat { login, .. } => (None, login.clone()),
            AdmissionOrigin::Member { actor, login, .. } => {
                (Some(actor.clone()), Some(login.clone()))
            }
            AdmissionOrigin::Background {
                client: Some(peer), ..
            } => {
                let member_turn = peer
                    .member
                    .map(|member| {
                        let login = peer.verified_identity.as_ref().ok_or_else(teams::denied)?;
                        self.member_turn_at_admission(
                            &member,
                            login.identity().clone(),
                            &summary,
                            false,
                        )
                    })
                    .transpose()?;
                (member_turn, peer.verified_identity.clone())
            }
            _ => (None, None),
        };
        let actor = origin.actor();
        let governed_memory = accepts_profile_memory
            .then(|| self.prepare_governed_memory(&session, &summary, verified_login.as_ref()))
            .flatten();
        let ordinary_chat = governed_memory.is_some()
            || matches!(origin, AdmissionOrigin::Chat { .. })
                && accepts_profile_memory
                && self.prepare_plain_memory(&session, &summary).await;
        let python_selection = if matches!(origin, AdmissionOrigin::Chat { .. })
            && attachments.is_empty()
            && mercury_engine::references::parse(&text).is_empty()
            && !mercury_engine::memory_capture::contains_inline_data(&text)
            && !config.contains_credential(&text)
            && self.python_source_is_active(&summary, &lock(&session.settings))
        {
            self.python_selection_at_admission()
        } else {
            None
        };
        let mut candidate = Receipt {
            id: new_id(),
            input_id: input,
            loop_occurrence: match &origin {
                AdmissionOrigin::Loop(occurrence) => Some(occurrence.clone()),
                _ => None,
            },
            text,
            priority: interrupt.priority(),
            replacement: interrupt.priority(),
            original_text_digest: None,
            attachments,
            rewound_attachments_digest: None,
            options: GenerationOptions::default(),
            model: String::new(),
            admitted_endpoint: None,
            sequence: 0,
            generation: 0,
            route_generation: initial_route_generation(),
            client_turn: origin.client_turn(),
            peer_admission: match &origin {
                AdmissionOrigin::Peer { admission, .. } => Some(admission.clone()),
                _ => None,
            },
            owner_epoch: None,
            status: "queued".into(),
            outcome: None,
            result: None,
            turn_index: None,
            legacy_turn_hint: None,
            admitted_ns: chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
            committed_ns: None,
            python_selection,
            python_delivery: None,
            unattended: telegram
                || matches!(
                    origin,
                    AdmissionOrigin::Loop(_)
                        | AdmissionOrigin::Peer { .. }
                        | AdmissionOrigin::Background {
                            unattended: true,
                            ..
                        }
                ),
            internal_background: matches!(origin, AdmissionOrigin::Background { client: None, .. }),
            model_route_pinned: match origin {
                AdmissionOrigin::Background {
                    scheduled_route, ..
                } => Some(scheduled_route.is_some()),
                _ => None,
            },
            channel: None,
            // Freeze native memory admission at submission. REL access also checks the binding.
            ordinary_chat,
            capture: None,
            memory_retention: None,
            group: None,
            member_turn,
            verified_login,
            governed_memory,
            actor: Some(actor),
            workspace,
            private_workspace: false,
            submitter: origin.submitter(),
            delegated_by: None,
        };
        let started = {
            let _admissions = lock(&self.admissions);
            drop((waiting, admission_span));
            let _authority = mercury_operations::Span::new(mercury_operations::Phase::Authority);
            let settings = lock(&session.settings);
            let mut config = lock(&session.config);
            let mut view = lock(&session.view);
            // A key rotation deferred while a turn ran applies here, before
            // this admission mints its endpoint scope, when no turn is
            // running now. Lock order: settings, config, view, pending.
            if !view.running
                && let Some(rotation) = lock(&session.pending_rotation).take()
            {
                config.api_key.clone_from(&rotation.api_key);
                config.base_url.clone_from(&rotation.config.base_url);
                config.kind = rotation.config.kind;
            }
            origin.check_route(&view, self.hosted_rooms)?;
            candidate.route_generation = view.authority.route.generation;
            if matches!(
                origin,
                AdmissionOrigin::Chat { .. } | AdmissionOrigin::Member { .. }
            ) && !origin.local_native()
                && candidate.attachments.iter().any(|attachment| {
                    !view.authority.staged.values().any(|staged| {
                        staged.content_digest() == attachment.content_digest()
                            && staged.byte_len() == attachment.byte_len()
                    })
                })
            {
                return Err(RpcError::invalid("File was not staged in this session"));
            }
            if matches!(
                origin,
                AdmissionOrigin::Chat { .. } | AdmissionOrigin::Member { .. }
            ) && candidate.route_generation > 1
                && candidate.attachments.iter().any(|attachment| {
                    !view
                        .authority
                        .staged
                        .values()
                        .any(|staged| staged == attachment)
                })
            {
                return Err(RpcError::invalid(
                    "Attach files again for the current session route",
                ));
            }
            // Compare peer request identity across transfers. An earlier route's
            // admission cannot become a new execution or report under a new lease.
            let existing = match &candidate.peer_admission {
                Some(peer) => view.authority.peer_receipt(peer),
                None => candidate.input_id.as_ref().and_then(|input| {
                    view.authority.receipts.iter().find(|receipt| {
                        receipt.peer_admission.is_none() && receipt.input_id.as_ref() == Some(input)
                    })
                }),
            };
            if let Some(existing) = existing {
                let local_background = matches!(&origin, AdmissionOrigin::Background { client: Some(peer), .. } if peer.local_native);
                existing.check_retry(&candidate, &view, local_background)?;
                return Ok(self.admission_value(existing, &sid));
            }
            self.require_admission()?;
            interrupt.check_controller(&view, &origin.actor())?;
            candidate.check_submission_workspace(&settings, &view)?;
            candidate.private_workspace = settings.private_workspace(&session.dir);
            if let Some(fence) = &fence {
                if fence.instance != self.instance_id {
                    return Err(RpcError::fenced(
                        "owner_changed",
                        "The gateway restarted; reconnect before sending",
                        &view,
                    ));
                }
                if fence.revision != view.revision || fence.generation != view.generation {
                    return Err(RpcError::fenced(
                        "revision_conflict",
                        "Session settings changed; reconnect before sending",
                        &view,
                    ));
                }
            }
            if let Some(occurrence) = &candidate.loop_occurrence {
                if let Some(existing) = view
                    .authority
                    .receipts
                    .iter()
                    .find(|receipt| receipt.loop_occurrence.as_ref() == Some(occurrence))
                {
                    return Ok(existing.value(&self.profile_id, &sid, self.authority_epoch, false));
                }
                let due = view.authority.session_loop.as_ref().filter(|state| {
                    state
                        .due_for(&session, chrono::Utc::now().timestamp_millis())
                        .as_ref()
                        == Some(occurrence)
                });
                let Some(state) = due.filter(|_| session_loop::eligible(&summary)) else {
                    return Ok(json!({"status":"stale"}));
                };
                candidate.text = state.wake_prompt(occurrence);
            }
            if let AdmissionOrigin::Background {
                scheduled_route: Some(route),
                ..
            } = &origin
            {
                let expected = route.admission_endpoint().map_err(RpcError::internal)?;
                if settings.model_endpoint.as_ref() != Some(&expected)
                    || config.model != route.config.model
                    || settings.generation_options.provider_group != route.group
                    || provider_catalog::ModelEndpoint::new(expected.id.clone(), &config)
                        .ok()
                        .as_ref()
                        != Some(&expected)
                {
                    return Err(RpcError::fenced(
                        "provider_changed",
                        "The scheduled provider changed after preparation",
                        &view,
                    ));
                }
            }
            // Snapshot settings while holding the same locks as session.mutate.
            // A concurrent model change must not slip between fencing and admission.
            candidate.model = config.model.clone();
            candidate.options = settings.generation_options.clone();
            let pending = view
                .authority
                .receipts
                .iter()
                .filter(|r| r.status != "terminal")
                .count();
            // An interrupting send is admitted beside the work it replaces; everything else
            // that is not a deliberate queue entry has to wait for the session.
            if interrupt.waits_behind_pending(pending, queue, &view) {
                return Err(RpcError::fenced(
                    "session_busy",
                    "Session has pending work",
                    &view,
                ));
            }
            let members = if let Some(id) = summary
                .bot
                .as_deref()
                .and_then(|bot| bot.strip_prefix("group:"))
            {
                let group = self
                    .library
                    .groups()
                    .map_err(RpcError::internal)?
                    .into_iter()
                    .find(|group| group.id == id)
                    .ok_or_else(|| RpcError::new(4004, "not_found", "Group no longer exists"))?;
                if group.members.is_empty() {
                    return Err(RpcError::invalid("Group has no members"));
                }
                let bots = self.library.registered_bots().map_err(RpcError::internal)?;
                GroupMember::capture(&group, &bots, &candidate.id, &summary.title)
                    .ok_or_else(|| RpcError::invalid("Group member no longer exists"))?
            } else {
                Vec::new()
            };
            if pending + members.len().max(1) > 51 {
                return Err(RpcError::new(4001, "queue_full", "Session queue is full"));
            }
            config
                .validate()
                .map_err(|e| RpcError::new(4001, "provider_configuration", e.to_string()))?;
            if !channel {
                candidate.admitted_endpoint = Some(match &settings.model_endpoint {
                    Some(binding) => binding.clone(),
                    None => {
                        provider_catalog::ModelEndpoint::new(None, &config).map_err(|error| {
                            RpcError::new(4001, "provider_configuration", error.to_string())
                        })?
                    }
                });
            }
            for file in &candidate.attachments {
                file.validate_snapshot(&session.dir)
                    .map_err(|e| RpcError::invalid(e.to_string()))?;
            }
            let mut next = view.authority.clone();
            if let Some(occurrence) = &candidate.loop_occurrence {
                next.session_loop
                    .as_mut()
                    .expect("validated due loop")
                    .reserve(occurrence);
            }
            candidate.sequence = next.receipts.len() as u64 + 1;
            candidate.group = members.first().cloned();
            next.receipts.push_back(candidate.clone());
            for member in members.into_iter().skip(1) {
                let display = &member.display;
                let mut child = candidate.clone();
                child.id = new_id();
                if child.peer_admission.is_none() {
                    child.input_id = Some(format!(
                        "group-child:{}:{}",
                        candidate.id,
                        next.receipts.len()
                    ));
                }
                child.text = format!(
                    "\u{2063}{display}\u{2063}@{display} — your turn. Reply to the group's last message in your own voice; the earlier replies above are from the other members."
                );
                child.original_text_digest = None;
                child.rewound_attachments_digest = None;
                child.attachments.clear();
                child.sequence = next.receipts.len() as u64 + 1;
                child.group = Some(member);
                next.receipts.push_back(child);
            }
            // A scheduled loop submission already holds the catalog fence. A
            // regular submit may encounter an older loop at the head of the queue.
            let mut catalog = None;
            let claim = if channel || telegram || !view.can_claim_on_submit(&settings)? {
                None
            } else {
                next.claim(
                    view.history.turns.len(),
                    self.authority_epoch,
                    self.hosted_rooms,
                    &settings,
                    true,
                    || {
                        if !matches!(origin, AdmissionOrigin::Loop(_)) {
                            catalog = self.catalog_edits.try_lock().ok();
                            if catalog.is_none() {
                                return false;
                            }
                        }
                        self.library
                            .session(&sid)
                            .is_ok_and(|summary| !summary.archived)
                            && view.authority.loop_ready(&session)
                    },
                    &|receipt| self.submitter_admits(&summary, receipt),
                )
                .map_err(|_| stale_workspace(&view))?
            };
            if claim.is_none() && next.cancel_unavailable_hosted_queue(self.hosted_rooms) {
                candidate = next
                    .receipts
                    .iter()
                    .find(|receipt| receipt.id == candidate.id)
                    .expect("candidate remains after queue settlement")
                    .clone();
            }
            self.publish_member_turn(candidate.member_turn.as_ref(), || {
                next.persist(&session.writer, None)
            })
            .map_err(|_| teams::denied())?
            .map_err(RpcError::internal)?;
            view.authority = next;
            view.revision += 1;
            self.skill_curator.note_activity();
            if let Some(claim) = claim {
                // The reply names this submission's own receipt, even when the
                // snapshot started it as a follower of an older head.
                candidate = view
                    .authority
                    .receipts
                    .iter()
                    .find(|receipt| receipt.id == candidate.id)
                    .cloned()
                    .unwrap_or_else(|| claim.head.clone());
                Self::begin(&mut view, &claim.head, self.shutdown.child_token());
                self.register_worker(session.clone(), claim);
                true
            } else {
                false
            }
        };
        if !started {
            self.emit(&session, "session.info", self.info(&session));
        }
        interrupt.committed(&session);
        Ok(self.admission_value(&candidate, &sid))
    }
}

#[cfg(test)]
mod publication_tests;
