//! Optional Microsoft Teams meeting pipeline authority. The gateway owns
//! notification admission, durable meeting jobs, delivery receipts and
//! revocation; the optional catalog plugin translates Graph protocol work.
mod methods;
mod store;
mod webhook;
mod worker;

pub(crate) use webhook::{notification as webhook_notification, validation as webhook_validation};

use crate::{RpcResult, Shared, stock_plugins::TeamsMeetingsPlugin};
use serde_json::Value;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::AtomicBool;
use std::{path::Path, sync::Arc};

pub(super) const METHODS: &[&str] = &[
    "meetings.status",
    "meetings.configure",
    "meetings.register_subscription",
    "meetings.revoke_subscription",
    "meetings.jobs",
];

pub(super) struct Meetings {
    pub(super) plugin: Option<TeamsMeetingsPlugin>,
    pub(super) notify: tokio::sync::Notify,
    #[cfg(any(test, feature = "test-support"))]
    pub(super) hold_delivery: AtomicBool,
}

impl Meetings {
    pub(super) fn new(plugin: Option<TeamsMeetingsPlugin>) -> Self {
        Self {
            plugin,
            notify: tokio::sync::Notify::new(),
            #[cfg(any(test, feature = "test-support"))]
            hold_delivery: AtomicBool::new(false),
        }
    }

    pub(super) fn wake(&self) {
        self.notify.notify_one();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn hold_delivery(&self, hold: bool) {
        self.hold_delivery
            .store(hold, std::sync::atomic::Ordering::SeqCst);
    }

    pub(super) fn delivery_held(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.hold_delivery.load(std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            false
        }
    }
}

pub(super) fn start(shared: Arc<Shared>) {
    if shared.meetings.plugin.is_none() {
        return;
    }
    let task_shared = shared.clone();
    shared.gateway_tasks.spawn(worker::run(task_shared));
}

pub(super) async fn method(
    shared: &Arc<Shared>,
    method: &str,
    params: &Value,
    peer: &crate::Peer,
) -> RpcResult {
    methods::handle(shared, method, params, peer).await
}

fn package_status(
    plugin: TeamsMeetingsPlugin,
    root: &Path,
) -> crate::stock_plugins::MeetingPackageStatus {
    (plugin.package)(root)
}
