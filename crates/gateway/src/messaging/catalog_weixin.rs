//! Reviewed Weixin peer conversations restored through the catalog adapter.
//! Committed deliveries survive reconnects so replays never duplicate.
use std::collections::BTreeMap;

/// The independently installable package every reviewed Weixin alias resolves to.
pub const CANONICAL_PACKAGE: &str = "weixin";

/// Map a reviewed catalog name to the canonical package name.
pub fn resolve_package(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "weixin" | "platforms/weixin" | "weixin-platform" => Some(CANONICAL_PACKAGE),
        _ => None,
    }
}

/// The reviewed account-to-peer mapping for one import.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewedPeerBinding {
    pub package_alias: String,
    pub account_id: String,
    pub peer_id: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WeixinPackageStatus {
    Ready {
        package: &'static str,
        version: String,
        account_id: String,
        peer_id: String,
    },
    MissingPackage {
        package: &'static str,
    },
    Disabled {
        package: &'static str,
    },
}

/// Resolve a reviewed peer binding against the installed package inventory.
/// A missing or disabled package is reported without starting a connection.
pub fn resolve_peer_binding(
    binding: &ReviewedPeerBinding,
    installed_packages: &BTreeMap<String, String>,
) -> WeixinPackageStatus {
    let package = resolve_package(&binding.package_alias).unwrap_or(CANONICAL_PACKAGE);
    if !binding.enabled {
        return WeixinPackageStatus::Disabled { package };
    }
    match installed_packages.get(package) {
        Some(version) => WeixinPackageStatus::Ready {
            package,
            version: version.clone(),
            account_id: binding.account_id.clone(),
            peer_id: binding.peer_id.clone(),
        },
        None => WeixinPackageStatus::MissingPackage { package },
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WeixinMedia {
    pub media_id: String,
    pub mime: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WeixinContent {
    Text(String),
    Media(WeixinMedia),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WeixinMessage {
    pub message_id: String,
    pub sequence: u64,
    pub account_id: String,
    pub peer_id: String,
    pub content: WeixinContent,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WeixinReceipt {
    pub message_id: String,
    pub sequence: u64,
    pub peer_id: String,
    pub media_id: Option<String>,
    pub reply_text: String,
}

/// The catalog adapter starts at most one connection and commits each inbound
/// message at most once at the reviewed peer. `committed` survives reconnects
/// so replayed messages produce no duplicate delivery and keep their order.
pub struct WeixinCatalogAdapter {
    binding: ReviewedPeerBinding,
    package_version: Option<String>,
    connected: bool,
    committed: BTreeMap<String, WeixinReceipt>,
    deliveries: Vec<WeixinReceipt>,
}

impl WeixinCatalogAdapter {
    pub fn new(binding: ReviewedPeerBinding, package_version: Option<String>) -> Self {
        Self {
            binding,
            package_version,
            connected: false,
            committed: BTreeMap::new(),
            deliveries: Vec::new(),
        }
    }

    /// Start the native connection. A disabled binding or a missing package is
    /// reported without starting anything.
    pub fn start(&mut self) -> Result<(), String> {
        if !self.binding.enabled {
            return Err("Weixin connection is disabled".into());
        }
        if self.package_version.is_none() {
            return Err("Weixin catalog package is not installed".into());
        }
        self.connected = true;
        Ok(())
    }

    /// Deliver a reply for an inbound message. Committed messages replay to
    /// `Ok(None)`; everything else is refused before any delivery happens.
    pub fn deliver(
        &mut self,
        msg: &WeixinMessage,
        reply_text: &str,
    ) -> Result<Option<WeixinReceipt>, String> {
        if !self.binding.enabled {
            return Err("Weixin connection is disabled".into());
        }
        if self.package_version.is_none() {
            return Err("Weixin catalog package is not installed".into());
        }
        if msg.account_id != self.binding.account_id || msg.peer_id != self.binding.peer_id {
            return Err(format!(
                "Message {} targets another account or peer",
                msg.message_id
            ));
        }
        if self.committed.contains_key(&msg.message_id) {
            return Ok(None);
        }
        if !self.connected {
            return Err("Weixin connection is not started".into());
        }
        let media_id = match &msg.content {
            WeixinContent::Text(_) => None,
            WeixinContent::Media(media) => Some(media.media_id.clone()),
        };
        let receipt = WeixinReceipt {
            message_id: msg.message_id.clone(),
            sequence: msg.sequence,
            peer_id: self.binding.peer_id.clone(),
            media_id,
            reply_text: reply_text.to_string(),
        };
        self.committed.insert(msg.message_id.clone(), receipt.clone());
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

    /// Delivery receipts in commit order; `sequence` preserves message order.
    pub fn deliveries(&self) -> &[WeixinReceipt] {
        &self.deliveries
    }

    pub fn is_committed(&self, message_id: &str) -> bool {
        self.committed.contains_key(message_id)
    }

    pub fn connected(&self) -> bool {
        self.connected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(alias: &str) -> ReviewedPeerBinding {
        ReviewedPeerBinding {
            package_alias: alias.into(),
            account_id: "acc-1".into(),
            peer_id: "peer-7".into(),
            enabled: true,
        }
    }

    fn installed() -> BTreeMap<String, String> {
        BTreeMap::from([("weixin".to_string(), "2.1.0".to_string())])
    }

    fn text(message_id: &str, sequence: u64) -> WeixinMessage {
        WeixinMessage {
            message_id: message_id.into(),
            sequence,
            account_id: "acc-1".into(),
            peer_id: "peer-7".into(),
            content: WeixinContent::Text("hello".into()),
        }
    }

    #[test]
    fn the_reviewed_peer_mapping_reports_missing_or_disabled_packages() {
        for alias in ["weixin", "platforms/weixin", "weixin-platform", "  WEIXIN "] {
            assert_eq!(resolve_package(alias), Some("weixin"), "{alias}");
        }
        assert_eq!(resolve_package("qqbot"), None);
        assert_eq!(
            resolve_peer_binding(&binding("weixin-platform"), &installed()),
            WeixinPackageStatus::Ready {
                package: "weixin",
                version: "2.1.0".into(),
                account_id: "acc-1".into(),
                peer_id: "peer-7".into(),
            }
        );
        assert_eq!(
            resolve_peer_binding(&binding("weixin"), &BTreeMap::new()),
            WeixinPackageStatus::MissingPackage { package: "weixin" }
        );
        let mut disabled = binding("weixin");
        disabled.enabled = false;
        assert_eq!(
            resolve_peer_binding(&disabled, &installed()),
            WeixinPackageStatus::Disabled { package: "weixin" }
        );
        // A missing package is reported without starting a connection.
        let mut adapter = WeixinCatalogAdapter::new(binding("weixin"), None);
        assert!(adapter.start().err().unwrap().contains("not installed"));
        assert!(!adapter.connected());
        let mut disabled = WeixinCatalogAdapter::new(
            ReviewedPeerBinding {
                enabled: false,
                ..binding("weixin")
            },
            Some("2.1.0".into()),
        );
        assert!(disabled.start().err().unwrap().contains("disabled"));
        assert!(!disabled.connected());
    }

    #[test]
    fn text_and_media_exchange_keeps_peer_order_and_identity_across_replay() {
        let mut adapter =
            WeixinCatalogAdapter::new(binding("weixin"), installed().get("weixin").cloned());
        adapter.start().unwrap();
        let media = WeixinMessage {
            content: WeixinContent::Media(WeixinMedia {
                media_id: "media-42".into(),
                mime: "image/jpeg".into(),
                sha256: "abc123".into(),
            }),
            ..text("m-2", 2)
        };
        let first = adapter.deliver(&text("m-1", 1), "pong").unwrap().unwrap();
        let second = adapter.deliver(&media, "seen").unwrap().unwrap();
        assert_eq!(first.peer_id, "peer-7");
        assert_eq!(first.media_id, None);
        assert_eq!(second.media_id.as_deref(), Some("media-42"));
        adapter.disconnect();
        adapter.reconnect();
        for msg in [&text("m-1", 1), &media] {
            assert_eq!(adapter.deliver(msg, "pong").unwrap(), None);
        }
        assert_eq!(adapter.deliveries().len(), 2);
        assert_eq!(
            adapter
                .deliveries()
                .iter()
                .map(|receipt| receipt.sequence)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        let wrong_peer = WeixinMessage {
            peer_id: "peer-9".into(),
            ..text("m-3", 3)
        };
        assert!(adapter.deliver(&wrong_peer, "pong").is_err());
        assert_eq!(adapter.deliveries().len(), 2);
        let third = adapter.deliver(&text("m-3", 3), "pong").unwrap().unwrap();
        assert_eq!(third.sequence, 3);
        assert!(adapter.is_committed("m-3"));
    }

    #[test]
    fn a_disabled_connection_stops_delivery() {
        let mut adapter = WeixinCatalogAdapter::new(binding("weixin"), Some("2.1.0".into()));
        adapter.start().unwrap();
        adapter.set_enabled(false);
        let error = adapter.deliver(&text("m-1", 1), "pong").err().unwrap();
        assert!(error.contains("disabled"), "{error}");
        adapter.set_enabled(true);
        adapter.deliver(&text("m-1", 1), "pong").unwrap();
        // Delivering before start is refused too.
        let mut unstarted = WeixinCatalogAdapter::new(binding("weixin"), Some("2.1.0".into()));
        assert!(unstarted.deliver(&text("m-9", 9), "pong").is_err());
        assert!(unstarted.deliveries().is_empty());
    }
}
