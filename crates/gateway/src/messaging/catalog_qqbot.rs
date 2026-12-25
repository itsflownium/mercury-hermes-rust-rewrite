//! Reviewed QQ Bot conversations delivered through the catalog adapter.
//! Committed events survive reconnects so repeated events never duplicate.
use std::collections::BTreeMap;

/// The independently installable package every reviewed QQ Bot alias resolves to.
pub const CANONICAL_PACKAGE: &str = "qqbot";

/// Map a reviewed catalog name to the canonical package name.
pub fn resolve_package(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "qqbot" | "platforms/qqbot" | "qqbot-platform" => Some(CANONICAL_PACKAGE),
        _ => None,
    }
}

/// The reviewed account-to-target mapping for one import.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewedQqBinding {
    pub package_alias: String,
    pub account_id: String,
    pub target_id: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QqPackageStatus {
    Ready {
        package: &'static str,
        version: String,
        account_id: String,
        target_id: String,
    },
    Unavailable {
        package: &'static str,
        active: bool,
    },
    Disabled {
        package: &'static str,
    },
}

/// Resolve a reviewed binding against the installed package inventory. An
/// unavailable package is reported inactive; nothing is started.
pub fn resolve_qq_binding(
    binding: &ReviewedQqBinding,
    installed_packages: &BTreeMap<String, String>,
) -> QqPackageStatus {
    let package = resolve_package(&binding.package_alias).unwrap_or(CANONICAL_PACKAGE);
    if !binding.enabled {
        return QqPackageStatus::Disabled { package };
    }
    match installed_packages.get(package) {
        Some(version) => QqPackageStatus::Ready {
            package,
            version: version.clone(),
            account_id: binding.account_id.clone(),
            target_id: binding.target_id.clone(),
        },
        None => QqPackageStatus::Unavailable {
            package,
            active: false,
        },
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QqInboundEvent {
    pub event_id: String,
    pub account_id: String,
    pub target_id: String,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QqOutboundReceipt {
    pub event_id: String,
    pub account_id: String,
    pub target_id: String,
    pub reply_text: String,
}

/// The catalog adapter commits each inbound event at most once at the reviewed
/// target. `committed` survives reconnects so repeated events never duplicate.
pub struct QqBotCatalogAdapter {
    binding: ReviewedQqBinding,
    package_version: Option<String>,
    connected: bool,
    committed: BTreeMap<String, QqOutboundReceipt>,
    deliveries: Vec<QqOutboundReceipt>,
}

impl QqBotCatalogAdapter {
    pub fn new(binding: ReviewedQqBinding, package_version: Option<String>) -> Self {
        Self {
            binding,
            package_version,
            connected: true,
            committed: BTreeMap::new(),
            deliveries: Vec::new(),
        }
    }

    /// The adapter is active only while the connection is enabled, the package
    /// is installed and the transport is connected.
    pub fn active(&self) -> bool {
        self.binding.enabled && self.package_version.is_some() && self.connected
    }

    /// Deliver a reply for an inbound event. Committed events replay to
    /// `Ok(None)`; everything else is refused before any delivery happens.
    pub fn deliver(
        &mut self,
        event: &QqInboundEvent,
        reply_text: &str,
    ) -> Result<Option<QqOutboundReceipt>, String> {
        if !self.binding.enabled {
            return Err("QQ Bot connection is disabled".into());
        }
        if self.package_version.is_none() {
            return Err("QQ Bot catalog package is not installed".into());
        }
        if event.account_id != self.binding.account_id || event.target_id != self.binding.target_id {
            return Err(format!(
                "Event {} targets another account or conversation",
                event.event_id
            ));
        }
        if self.committed.contains_key(&event.event_id) {
            return Ok(None);
        }
        if !self.connected {
            return Err("QQ Bot transport is disconnected".into());
        }
        let receipt = QqOutboundReceipt {
            event_id: event.event_id.clone(),
            account_id: self.binding.account_id.clone(),
            target_id: self.binding.target_id.clone(),
            reply_text: reply_text.to_string(),
        };
        self.committed.insert(event.event_id.clone(), receipt.clone());
        self.deliveries.push(receipt.clone());
        Ok(Some(receipt))
    }

    /// The transport dropped; committed state is preserved for replay.
    pub fn disconnect(&mut self) {
        self.connected = false;
    }

    /// The transport is re-established without losing committed deliveries.
    pub fn reconnect(&mut self) {
        self.connected = true;
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.binding.enabled = enabled;
    }

    pub fn deliveries(&self) -> &[QqOutboundReceipt] {
        &self.deliveries
    }

    pub fn is_committed(&self, event_id: &str) -> bool {
        self.committed.contains_key(event_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(alias: &str) -> ReviewedQqBinding {
        ReviewedQqBinding {
            package_alias: alias.into(),
            account_id: "qq-acc-1".into(),
            target_id: "c2c-7".into(),
            enabled: true,
        }
    }

    fn installed() -> BTreeMap<String, String> {
        BTreeMap::from([("qqbot".to_string(), "3.0.1".to_string())])
    }

    fn event(event_id: &str) -> QqInboundEvent {
        QqInboundEvent {
            event_id: event_id.into(),
            account_id: "qq-acc-1".into(),
            target_id: "c2c-7".into(),
            text: "hello".into(),
        }
    }

    #[test]
    fn the_reviewed_mapping_reports_unavailable_or_disabled_packages() {
        for alias in ["qqbot", "platforms/qqbot", "qqbot-platform", "  QQBot "] {
            assert_eq!(resolve_package(alias), Some("qqbot"), "{alias}");
        }
        assert_eq!(resolve_package("weixin"), None);
        assert_eq!(
            resolve_qq_binding(&binding("qqbot-platform"), &installed()),
            QqPackageStatus::Ready {
                package: "qqbot",
                version: "3.0.1".into(),
                account_id: "qq-acc-1".into(),
                target_id: "c2c-7".into(),
            }
        );
        assert_eq!(
            resolve_qq_binding(&binding("qqbot"), &BTreeMap::new()),
            QqPackageStatus::Unavailable {
                package: "qqbot",
                active: false
            }
        );
        let mut disabled = binding("qqbot");
        disabled.enabled = false;
        assert_eq!(
            resolve_qq_binding(&disabled, &installed()),
            QqPackageStatus::Disabled { package: "qqbot" }
        );
        // An unavailable package stays inactive.
        let adapter = QqBotCatalogAdapter::new(binding("qqbot"), None);
        assert!(!adapter.active());
    }

    #[test]
    fn a_supported_conversation_repeats_once_across_reconnect() {
        let mut adapter =
            QqBotCatalogAdapter::new(binding("qqbot"), installed().get("qqbot").cloned());
        assert!(adapter.active());
        let receipt = adapter.deliver(&event("e-1"), "pong").unwrap().unwrap();
        assert_eq!(receipt.account_id, "qq-acc-1");
        assert_eq!(receipt.target_id, "c2c-7");
        adapter.disconnect();
        adapter.reconnect();
        assert_eq!(adapter.deliver(&event("e-1"), "pong").unwrap(), None);
        assert_eq!(adapter.deliveries().len(), 1);
        assert!(adapter.is_committed("e-1"));
        let wrong_account = QqInboundEvent {
            account_id: "qq-acc-2".into(),
            ..event("e-2")
        };
        assert!(adapter.deliver(&wrong_account, "pong").is_err());
        let wrong_target = QqInboundEvent {
            target_id: "group-3".into(),
            ..event("e-3")
        };
        assert!(adapter.deliver(&wrong_target, "pong").is_err());
        assert_eq!(adapter.deliveries().len(), 1);
    }

    #[test]
    fn a_disabled_connection_stops_delivery() {
        let mut adapter = QqBotCatalogAdapter::new(binding("qqbot"), Some("3.0.1".into()));
        adapter.set_enabled(false);
        assert!(!adapter.active());
        let error = adapter.deliver(&event("e-1"), "pong").err().unwrap();
        assert!(error.contains("disabled"), "{error}");
        adapter.set_enabled(true);
        adapter.deliver(&event("e-1"), "pong").unwrap();
        let mut absent = QqBotCatalogAdapter::new(binding("qqbot"), None);
        assert!(!absent.active());
        let error = absent.deliver(&event("e-2"), "pong").err().unwrap();
        assert!(error.contains("not installed"), "{error}");
        assert!(absent.deliveries().is_empty());
        adapter.disconnect();
        assert!(!adapter.active());
        let error = adapter.deliver(&event("e-4"), "pong").err().unwrap();
        assert!(error.contains("disconnected"), "{error}");
    }
}
