//! Signal linked-device readiness and listener recovery for the opt-in Signal adapter.
//! The adapter is off by default: while it is disabled nothing here probes the daemon, and
//! ordinary chat on the profile is untouched. The `DaemonProbe` trait keeps the readiness
//! evaluation pure so a disposable daemon fixture — in memory or on loopback — can stand in
//! for `signal-cli` in tests.

/// Adapter settings. `enabled` defaults to `false`; `min_version` is the oldest supported
/// signal-cli daemon, matching the JSON-RPC surface Mercury expects.
#[derive(Clone, Debug, PartialEq)]
pub struct SignalConfig {
    pub enabled: bool,
    pub daemon_url: String,
    pub account: String,
    pub min_version: (u32, u32, u32),
}
impl Default for SignalConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            daemon_url: "http://127.0.0.1:8080".into(),
            account: String::new(),
            min_version: (0, 13, 0),
        }
    }
}

/// Where the link stands. Every variant carries what an operator needs to act on it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Readiness {
    /// The adapter is off — by far the normal state; nothing is probed or started.
    #[default]
    Disabled,
    /// The daemon answers, its version is supported, the account is linked and the stream is up.
    Ready { account: String, version: String },
    /// The daemon did not answer a basic call or answered unintelligibly.
    DaemonUnavailable { detail: String },
    /// The daemon answered but is older than the supported protocol floor.
    UnsupportedVersion { found: String, minimum: String },
    /// The daemon runs but the configured account is not linked to it.
    MissingLinkedAccount { account: String },
    /// Account and version are fine but the receive stream broke.
    StreamInterrupted { detail: String },
}
impl Readiness {
    /// One sentence telling the operator the state and the next concrete step, if any.
    pub fn actionable_status(&self) -> String {
        match self {
            Self::Disabled => "Signal is off. Enable the adapter in the profile's connection settings to link a device.".into(),
            Self::Ready { account, version } => format!("Linked device {account} is listening on signal-cli {version}."),
            Self::DaemonUnavailable { detail } => format!("Cannot reach the signal-cli daemon: {detail}. Start `signal-cli daemon` and check the daemon address."),
            Self::UnsupportedVersion { found, minimum } => format!("signal-cli {found} is too old for this adapter; install {minimum} or newer, then repair the connection."),
            Self::MissingLinkedAccount { account } => format!("The daemon has no linked account {account}; run `signal-cli link` for that account, then repair."),
            Self::StreamInterrupted { detail } => format!("The receive stream broke: {detail}. Repair the connection to resume listening."),
        }
    }
}

/// The daemon surface Mercury needs to decide readiness, kept deliberately narrow so a fixture
/// can implement it without a real `signal-cli` process.
pub trait DaemonProbe {
    /// The daemon's version string, e.g. `"0.13.4"`.
    fn version(&self) -> Result<String, String>;
    /// The accounts currently linked to the daemon.
    fn accounts(&self) -> Result<Vec<String>, String>;
    /// `Ok(())` while the receive stream is alive.
    fn stream_healthy(&self) -> Result<(), String>;
}

/// Parse `"major.minor.patch"`; trailing labels after the patch number are ignored.
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.trim().splitn(4, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch_text = parts.next()?;
    let patch = patch_text
        .split(['-', '+'])
        .next()?
        .parse()
        .ok()?;
    Some((major, minor, patch))
}

/// Walk the readiness ladder: disabled → daemon answers → version supported → account linked →
/// stream healthy. The first failure wins; each rung is a distinct, actionable state.
pub fn evaluate_readiness(config: &SignalConfig, probe: &dyn DaemonProbe) -> Readiness {
    if !config.enabled {
        return Readiness::Disabled;
    }
    let version = match probe.version() {
        Ok(version) => version,
        Err(detail) => return Readiness::DaemonUnavailable { detail },
    };
    let Some(found) = parse_version(&version) else {
        return Readiness::DaemonUnavailable {
            detail: format!("unreadable daemon version {version:?}"),
        };
    };
    if found < config.min_version {
        let (major, minor, patch) = config.min_version;
        return Readiness::UnsupportedVersion {
            found: version,
            minimum: format!("{major}.{minor}.{patch}"),
        };
    }
    match probe.accounts() {
        Ok(accounts) if accounts.iter().any(|account| account == &config.account) => {}
        Ok(_) => {
            return Readiness::MissingLinkedAccount {
                account: config.account.clone(),
            };
        }
        Err(detail) => return Readiness::DaemonUnavailable { detail },
    }
    if let Err(detail) = probe.stream_healthy() {
        return Readiness::StreamInterrupted { detail };
    }
    Readiness::Ready {
        account: config.account.clone(),
        version,
    }
}

/// Owns the receive listener's lifecycle so unlink → restart → repair never leaves two listeners
/// on the same device. Generations identify which listener a callback belongs to; only the active
/// generation is wired up, and `active_count` never exceeds one.
#[derive(Default)]
pub struct ListenerCoordinator {
    active_generation: Option<u64>,
    next_generation: u64,
    active_count: usize,
    status: Readiness,
}
impl ListenerCoordinator {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn status(&self) -> &Readiness {
        &self.status
    }
    pub fn active_count(&self) -> usize {
        self.active_count
    }
    pub fn active_generation(&self) -> Option<u64> {
        self.active_generation
    }

    /// Evaluate and, when the device is ready, start its listener. A disabled adapter never probes.
    pub fn connect(&mut self, config: &SignalConfig, probe: &dyn DaemonProbe) -> Readiness {
        self.retire();
        self.settle(evaluate_readiness(config, probe))
    }

    /// The stream broke: drop the listener and record why, without probing the daemon.
    pub fn mark_interrupted(&mut self, detail: impl Into<String>) {
        self.retire();
        self.status = Readiness::StreamInterrupted {
            detail: detail.into(),
        };
    }

    /// Retire whatever listener ran before probing again, then start at most one replacement —
    /// the invariant that survives unlink, daemon restart and repeated repair.
    pub fn repair(&mut self, config: &SignalConfig, probe: &dyn DaemonProbe) -> Readiness {
        self.retire();
        self.settle(evaluate_readiness(config, probe))
    }

    /// Stop listening entirely.
    pub fn stop(&mut self) {
        self.retire();
        self.status = Readiness::Disabled;
    }

    fn settle(&mut self, status: Readiness) -> Readiness {
        if matches!(status, Readiness::Ready { .. }) {
            self.next_generation += 1;
            self.active_generation = Some(self.next_generation);
            self.active_count = 1;
        }
        self.status = status.clone();
        status
    }

    fn retire(&mut self) {
        self.active_generation = None;
        self.active_count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A disposable daemon: every probe is counted and each answer is swappable to simulate an
    /// unlink or a restart.
    struct FakeDaemon {
        probes: Cell<usize>,
        version: Result<String, String>,
        accounts: Result<Vec<String>, String>,
        stream: Result<(), String>,
    }
    impl DaemonProbe for FakeDaemon {
        fn version(&self) -> Result<String, String> {
            self.probes.set(self.probes.get() + 1);
            self.version.clone()
        }
        fn accounts(&self) -> Result<Vec<String>, String> {
            self.probes.set(self.probes.get() + 1);
            self.accounts.clone()
        }
        fn stream_healthy(&self) -> Result<(), String> {
            self.probes.set(self.probes.get() + 1);
            self.stream.clone()
        }
    }

    fn ready_daemon() -> FakeDaemon {
        FakeDaemon {
            probes: Cell::new(0),
            version: Ok("0.13.2".into()),
            accounts: Ok(vec!["+15551234567".into()]),
            stream: Ok(()),
        }
    }

    fn enabled() -> SignalConfig {
        SignalConfig {
            enabled: true,
            account: "+15551234567".into(),
            ..Default::default()
        }
    }

    /// Acceptance 1: disabled means no daemon at all — ordinary chat starts without it, and
    /// enabling uses the configured account and daemon settings as-is.
    #[test]
    fn a_disabled_adapter_never_touches_the_daemon() {
        let daemon = ready_daemon();
        let config = SignalConfig::default();
        assert_eq!(evaluate_readiness(&config, &daemon), Readiness::Disabled);
        let mut coordinator = ListenerCoordinator::new();
        assert_eq!(coordinator.connect(&config, &daemon), Readiness::Disabled);
        assert_eq!(coordinator.repair(&config, &daemon), Readiness::Disabled);
        assert_eq!(daemon.probes.get(), 0, "disabled: the daemon is never probed");
        assert_eq!(coordinator.active_count(), 0);
        // Enabling flips onto the configured account with no other ceremony.
        assert_eq!(
            coordinator.connect(&enabled(), &daemon),
            Readiness::Ready {
                account: "+15551234567".into(),
                version: "0.13.2".into()
            }
        );
        assert_eq!(coordinator.active_count(), 1);
    }

    /// Acceptance 2: each failure rung is a distinct state with a distinct, actionable message.
    #[test]
    fn every_state_is_distinguished_and_actionable() {
        let config = enabled();
        let mut daemon = ready_daemon();
        assert_eq!(
            evaluate_readiness(&config, &daemon),
            Readiness::Ready {
                account: "+15551234567".into(),
                version: "0.13.2".into()
            }
        );
        daemon.version = Err("connection refused".into());
        assert_eq!(
            evaluate_readiness(&config, &daemon),
            Readiness::DaemonUnavailable {
                detail: "connection refused".into()
            }
        );
        daemon.version = Ok("0.12.0".into());
        assert_eq!(
            evaluate_readiness(&config, &daemon),
            Readiness::UnsupportedVersion {
                found: "0.12.0".into(),
                minimum: "0.13.0".into()
            }
        );
        daemon.version = Ok("not-a-version".into());
        assert!(matches!(
            evaluate_readiness(&config, &daemon),
            Readiness::DaemonUnavailable { .. }
        ));
        daemon.version = Ok("0.13.2".into());
        daemon.accounts = Ok(vec!["+19998887777".into()]);
        assert_eq!(
            evaluate_readiness(&config, &daemon),
            Readiness::MissingLinkedAccount {
                account: "+15551234567".into()
            }
        );
        daemon.accounts = Err("account list failed".into());
        assert!(matches!(
            evaluate_readiness(&config, &daemon),
            Readiness::DaemonUnavailable { .. }
        ));
        daemon.accounts = Ok(vec!["+15551234567".into()]);
        daemon.stream = Err("receive closed".into());
        assert_eq!(
            evaluate_readiness(&config, &daemon),
            Readiness::StreamInterrupted {
                detail: "receive closed".into()
            }
        );
        // Every variant produces a distinct message that names the operator's next step.
        let statuses: Vec<String> = [
            Readiness::Disabled,
            Readiness::Ready {
                account: "a".into(),
                version: "v".into(),
            },
            Readiness::DaemonUnavailable { detail: "d".into() },
            Readiness::UnsupportedVersion {
                found: "f".into(),
                minimum: "m".into(),
            },
            Readiness::MissingLinkedAccount { account: "a".into() },
            Readiness::StreamInterrupted { detail: "d".into() },
        ]
        .iter()
        .map(Readiness::actionable_status)
        .collect();
        assert!(statuses.iter().all(|status| !status.is_empty()));
        for (index, status) in statuses.iter().enumerate() {
            assert!(
                !statuses.iter().skip(index + 1).any(|other| other == status),
                "status messages must stay distinguishable"
            );
        }
        assert!(statuses[2].contains("signal-cli daemon"));
        assert!(statuses[3].contains("or newer"));
        assert!(statuses[4].contains("link"));
        assert!(statuses[5].contains("Repair"));
    }

    /// Acceptance 3: unlink → daemon restart → repeated repair never leaves a second listener.
    #[test]
    fn repair_never_starts_duplicate_listeners() {
        let config = enabled();
        let mut daemon = ready_daemon();
        let mut coordinator = ListenerCoordinator::new();
        assert!(matches!(
            coordinator.connect(&config, &daemon),
            Readiness::Ready { .. }
        ));
        assert_eq!((coordinator.active_count(), coordinator.active_generation()), (1, Some(1)));

        // The device is unlinked: the daemon drops the account, then the stream dies.
        coordinator.mark_interrupted("socket reset");
        assert_eq!(coordinator.active_count(), 0);
        assert!(matches!(
            coordinator.status(),
            Readiness::StreamInterrupted { .. }
        ));
        daemon.accounts = Ok(vec![]);
        assert!(matches!(
            coordinator.repair(&config, &daemon),
            Readiness::MissingLinkedAccount { .. }
        ));
        assert_eq!(coordinator.active_count(), 0, "no listener without a linked account");

        // The daemon restarts with the account linked again; repair starts exactly one listener.
        daemon.accounts = Ok(vec!["+15551234567".into()]);
        assert!(matches!(
            coordinator.repair(&config, &daemon),
            Readiness::Ready { .. }
        ));
        assert_eq!((coordinator.active_count(), coordinator.active_generation()), (1, Some(2)));

        // Repeated repairs replace, never stack.
        for generation in 3..=5 {
            assert!(matches!(
                coordinator.repair(&config, &daemon),
                Readiness::Ready { .. }
            ));
            assert_eq!(
                (coordinator.active_count(), coordinator.active_generation()),
                (1, Some(generation))
            );
        }

        // A repair landing on a dead daemon also leaves nothing running.
        daemon.version = Err("connection refused".into());
        assert!(matches!(
            coordinator.repair(&config, &daemon),
            Readiness::DaemonUnavailable { .. }
        ));
        assert_eq!(coordinator.active_count(), 0);
        coordinator.stop();
        assert_eq!((coordinator.active_count(), coordinator.active_generation()), (0, None));
        assert_eq!(coordinator.status(), &Readiness::Disabled);
    }
}
