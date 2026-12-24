//! Reviewed Feishu and Lark catalog imports bound to the native chat and card
//! adapter. Both storefronts resolve to one independently installable package.
use std::collections::BTreeMap;

/// The single package every reviewed Feishu/Lark alias resolves to.
pub const CANONICAL_PACKAGE: &str = "feishu";

/// Map a reviewed catalog alias to the canonical package name.
pub fn resolve_alias(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "feishu" | "lark" | "platforms/feishu" | "platforms/lark" | "feishu-platform"
        | "lark-platform" => Some(CANONICAL_PACKAGE),
        _ => None,
    }
}

/// The reviewed conversation and account mapping for one import.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewedBinding {
    pub alias: String,
    pub account_id: String,
    pub conversation_id: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PackageStatus {
    Ready {
        package: &'static str,
        version: String,
        account_id: String,
        conversation_id: String,
    },
    MissingPackage {
        package: &'static str,
        alias: String,
    },
    Disabled {
        package: &'static str,
    },
}

/// Resolve a reviewed binding against the installed package inventory.
pub fn resolve_binding(
    binding: &ReviewedBinding,
    installed_packages: &BTreeMap<String, String>,
) -> PackageStatus {
    let package = resolve_alias(&binding.alias).unwrap_or(CANONICAL_PACKAGE);
    if !binding.enabled {
        return PackageStatus::Disabled { package };
    }
    match installed_packages.get(package) {
        Some(version) => PackageStatus::Ready {
            package,
            version: version.clone(),
            account_id: binding.account_id.clone(),
            conversation_id: binding.conversation_id.clone(),
        },
        None => PackageStatus::MissingPackage {
            package,
            alias: binding.alias.clone(),
        },
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FeishuEventKind {
    ChatMessage { text: String },
    CardAction { action_id: String, value: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeishuEvent {
    pub event_id: String,
    pub account_id: String,
    pub conversation_id: String,
    pub kind: FeishuEventKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeishuReceipt {
    pub event_id: String,
    pub destination: String,
    pub reply_text: String,
}

/// The catalog adapter commits each inbound event at most once at the reviewed
/// destination. `committed` survives reconnects so replays never duplicate.
pub struct FeishuCatalogAdapter {
    binding: ReviewedBinding,
    package_version: Option<String>,
    connected: bool,
    committed: BTreeMap<String, FeishuReceipt>,
    deliveries: Vec<FeishuReceipt>,
}

impl FeishuCatalogAdapter {
    pub fn new(binding: ReviewedBinding, package_version: Option<String>) -> Self {
        Self {
            binding,
            package_version,
            connected: true,
            committed: BTreeMap::new(),
            deliveries: Vec::new(),
        }
    }

    /// Deliver a reply for an inbound event. Committed events replay to
    /// `Ok(None)`; everything else is refused before any delivery happens.
    pub fn deliver(
        &mut self,
        event: &FeishuEvent,
        reply_text: &str,
    ) -> Result<Option<FeishuReceipt>, String> {
        if !self.binding.enabled {
            return Err("Feishu/Lark connection is disabled".into());
        }
        if self.package_version.is_none() {
            return Err("Feishu/Lark catalog package is not installed".into());
        }
        if event.account_id != self.binding.account_id
            || event.conversation_id != self.binding.conversation_id
        {
            return Err(format!(
                "Event {} targets another account or conversation",
                event.event_id
            ));
        }
        if self.committed.contains_key(&event.event_id) {
            return Ok(None);
        }
        if !self.connected {
            return Err("Feishu/Lark transport is disconnected".into());
        }
        let receipt = FeishuReceipt {
            event_id: event.event_id.clone(),
            destination: self.binding.conversation_id.clone(),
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

    /// The transport is re-established. Committed events stay committed, so a
    /// replayed event produces no duplicate delivery.
    pub fn reconnect(&mut self) {
        self.connected = true;
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.binding.enabled = enabled;
    }

    pub fn deliveries(&self) -> &[FeishuReceipt] {
        &self.deliveries
    }

    pub fn is_committed(&self, event_id: &str) -> bool {
        self.committed.contains_key(event_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(alias: &str) -> ReviewedBinding {
        ReviewedBinding {
            alias: alias.into(),
            account_id: "acc-1".into(),
            conversation_id: "conv-9".into(),
            enabled: true,
        }
    }

    fn installed() -> BTreeMap<String, String> {
        BTreeMap::from([("feishu".to_string(), "1.4.2".to_string())])
    }

    fn chat(event_id: &str) -> FeishuEvent {
        FeishuEvent {
            event_id: event_id.into(),
            account_id: "acc-1".into(),
            conversation_id: "conv-9".into(),
            kind: FeishuEventKind::ChatMessage {
                text: "hello".into(),
            },
        }
    }

    #[test]
    fn every_reviewed_alias_resolves_to_one_package() {
        for alias in [
            "feishu",
            "lark",
            "platforms/feishu",
            "platforms/lark",
            "feishu-platform",
            "lark-platform",
            "  Lark  ",
            "FEISHU",
        ] {
            assert_eq!(resolve_alias(alias), Some("feishu"), "{alias}");
        }
        assert_eq!(resolve_alias("telegram"), None);
        let status = resolve_binding(&binding("lark"), &installed());
        assert_eq!(
            status,
            PackageStatus::Ready {
                package: "feishu",
                version: "1.4.2".into(),
                account_id: "acc-1".into(),
                conversation_id: "conv-9".into(),
            }
        );
        let missing = resolve_binding(&binding("feishu"), &BTreeMap::new());
        assert_eq!(
            missing,
            PackageStatus::MissingPackage {
                package: "feishu",
                alias: "feishu".into()
            }
        );
        let mut disabled = binding("feishu-platform");
        disabled.enabled = false;
        assert_eq!(
            resolve_binding(&disabled, &installed()),
            PackageStatus::Disabled { package: "feishu" }
        );
    }

    #[test]
    fn chat_and_card_replies_commit_once_across_reconnect() {
        let mut adapter = FeishuCatalogAdapter::new(binding("feishu"), installed().get("feishu").cloned());
        let receipt = adapter.deliver(&chat("e-1"), "pong").unwrap().unwrap();
        assert_eq!(receipt.destination, "conv-9");
        let card = FeishuEvent {
            kind: FeishuEventKind::CardAction {
                action_id: "approve".into(),
                value: "yes".into(),
            },
            ..chat("e-2")
        };
        adapter.deliver(&card, "done").unwrap().unwrap();
        adapter.disconnect();
        adapter.reconnect();
        for event in [&chat("e-1"), &card] {
            assert_eq!(adapter.deliver(event, "pong").unwrap(), None);
        }
        assert_eq!(adapter.deliveries().len(), 2);
        for event in [&chat("e-1"), &card] {
            assert!(adapter.is_committed(&event.event_id));
            assert_eq!(
                adapter.deliveries()[0].destination,
                adapter.deliveries()[1].destination
            );
        }
        let wrong_account = FeishuEvent {
            account_id: "acc-2".into(),
            ..chat("e-3")
        };
        assert!(adapter.deliver(&wrong_account, "pong").is_err());
        let wrong_conversation = FeishuEvent {
            conversation_id: "conv-7".into(),
            ..chat("e-4")
        };
        assert!(adapter.deliver(&wrong_conversation, "pong").is_err());
        assert_eq!(adapter.deliveries().len(), 2);
    }

    #[test]
    fn delivery_stops_when_disabled_or_uninstalled() {
        let mut adapter = FeishuCatalogAdapter::new(binding("lark"), Some("1.4.2".into()));
        adapter.set_enabled(false);
        let error = adapter.deliver(&chat("e-1"), "pong").err().unwrap();
        assert!(error.contains("disabled"), "{error}");
        adapter.set_enabled(true);
        adapter.deliver(&chat("e-1"), "pong").unwrap();
        let mut absent = FeishuCatalogAdapter::new(binding("feishu"), None);
        let error = absent.deliver(&chat("e-1"), "pong").err().unwrap();
        assert!(error.contains("not installed"), "{error}");
        assert!(absent.deliveries().is_empty());
    }
}
