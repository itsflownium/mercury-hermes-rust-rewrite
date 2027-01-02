//! DEPRECATED: the engine's side of the adapter for old plugins (python-host/src/legacy/). It goes with that folder:
//! when upstream deprecates these plugins, or when it causes too many problems. To remove it, delete this file and
//! legacy_tests.rs, and take out the lines that a `legacy` comment marks.

use super::Fault;
use crate::{mcp::Stdio, plugin_worker::{GuardOff, StalePackages}};
use serde_json::Value;
use std::time::Duration;

const SWITCH: &str = "MERCURY_LEGACY_PLUGINS";
/// The host's code for a plugin that did not load and can get a second load (`python-host/src/legacy/mod.rs`).
const SECOND_LOAD_ERROR: i64 = -32012;
/// The time for both loads. A start holds the installation lock, and an install waits 45 seconds for that lock.
const BOTH_LOADS: Duration = Duration::from_secs(40);

/// The plugin did not load. A new host process can load it without the parts that Mercury lacks.
#[derive(Debug)]
pub(crate) struct SecondLoad {
    message: String,
    /// The first load saw a guard.
    guard_off: bool,
}

impl std::fmt::Display for SecondLoad {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SecondLoad {}

impl SecondLoad {
    /// The process for the second load. When the first load had a guard, the second one must have one too.
    pub(super) fn process(&self, host: Stdio) -> Stdio {
        with_switch(host, if self.guard_off { "retry_guard" } else { "retry" })
    }

    /// The error of a second load that failed. It keeps what the first load knew: an installed agent must not run the
    /// tools of a plugin with a guard.
    pub(super) fn failed(&self, error: anyhow::Error) -> anyhow::Error {
        if self.guard_off && !error.is::<GuardOff>() && !error.is::<StalePackages>() {
            return GuardOff(error.to_string()).into();
        }
        error
    }
}

/// The host's offer of a second load. Only the code of its error reply selects it, never the text.
pub(crate) fn second_load(error: &Value) -> Option<SecondLoad> {
    let message = error["message"].as_str().unwrap_or("Plugin request failed").to_owned();
    (error["code"] == SECOND_LOAD_ERROR).then(|| SecondLoad { message, guard_off: error["guard_off"] == true })
}

fn with_switch(mut host: Stdio, value: &str) -> Stdio {
    host.env.push((SWITCH.into(), value.into()));
    host
}

/// The host process for the first load. It learns which plugins can get a second load: when an installed agent can serve
/// the tools of a plugin that names no guard, only one with a guard.
pub(super) fn first(host: Stdio, agent_can_serve: bool) -> Stdio {
    with_switch(host, if agent_can_serve { "guards" } else { "all" })
}

/// The time that is left for the second load.
pub(super) fn time_left(first_load: Duration) -> Duration { BOTH_LOADS.saturating_sub(first_load) }

/// What the chat hears about a plugin that is on, from the host's word for it.
pub(super) fn fault(state: &str) -> Option<Fault> {
    match state {
        "partial" => Some(Fault::Partial),
        "middleware" => Some(Fault::Middleware),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Stdio {
        Stdio {
            command: "host".into(), args: vec!["serve".into()], env: vec![("A".into(), "b".into())], cwd: "data".into(),
            inherit: crate::environment::Inherit::Plugin,
        }
    }

    #[test]
    fn the_engine_tells_each_process_which_load_it_is() {
        let offer = |guard_off| SecondLoad { message: "why".into(), guard_off };
        for (process, value) in [
            (first(host(), true), "guards"), (first(host(), false), "all"),
            (offer(false).process(host()), "retry"), (offer(true).process(host()), "retry_guard"),
        ] {
            assert_eq!((process.command.as_str(), process.args.len(), process.cwd.to_str()), ("host", 1, Some("data")));
            assert_eq!(process.env, [("A", "b"), (SWITCH, value)].map(|(name, value)| (name.to_owned(), value.to_owned())));
        }
    }

    #[test]
    fn both_loads_end_before_an_install_gives_up_on_the_lock() {
        for (first, left) in [(0, 40), (29, 11), (40, 0), (90, 0)] {
            assert_eq!(time_left(Duration::from_secs(first)), Duration::from_secs(left));
        }
    }

    #[test]
    fn only_the_code_of_the_reply_offers_a_second_load() {
        for (extra, guard_off) in [(serde_json::json!(true), true), (serde_json::json!(false), false), (Value::Null, false)] {
            let offer = second_load(&serde_json::json!({"code": -32012, "message": "why", "guard_off": extra})).unwrap();
            assert_eq!((offer.to_string().as_str(), offer.guard_off), ("why", guard_off));
        }
        for code in [-32000, -32010, -32011] {
            assert!(second_load(&serde_json::json!({"code": code, "message": "-32012 second load", "guard_off": true})).is_none());
        }
        assert!(second_load(&serde_json::json!({"message": "-32012"})).is_none());
    }

    #[test]
    fn a_second_load_that_fails_keeps_the_guard_of_the_first_one() {
        let failed = |guard_off, error: anyhow::Error| SecondLoad { message: "first".into(), guard_off }.failed(error);
        let error = failed(true, anyhow::anyhow!("second"));
        assert!(error.is::<GuardOff>() && error.to_string() == "second", "{error}");
        assert!(!failed(false, anyhow::anyhow!("second")).is::<GuardOff>());
        assert!(failed(false, GuardOff("second".into()).into()).is::<GuardOff>());
        let old = failed(true, StalePackages("old".into()).into());
        assert!(old.is::<StalePackages>() && !old.is::<GuardOff>());
    }

    #[test]
    fn the_state_of_a_plugin_that_is_on_selects_the_warning() {
        let faults = ["", "partial", "middleware", "new"].map(fault);
        assert!(faults == [None, Some(Fault::Partial), Some(Fault::Middleware), None]);
    }
}
