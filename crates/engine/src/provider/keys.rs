//! Keep the request and rotation copies of provider tokens out of logs.
//! Callers must explicitly expose a key at protocol and redaction boundaries.
use zeroize::Zeroizing;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ProviderKey(Zeroizing<String>);

impl ProviderKey {
    pub(super) fn new(key: String) -> Self {
        Self(Zeroizing::new(key))
    }

    pub(super) fn expose(&self) -> &str {
        &self.0
    }

    /// Transfer ownership to a caller that needs the exact successful token.
    pub(super) fn into_string(mut self) -> String {
        std::mem::take(&mut self.0)
    }
}

impl std::fmt::Debug for ProviderKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Retain rotated keys for error redaction until the provider is dropped.
#[derive(Default)]
pub(super) struct ActiveKeys {
    pub(super) current: Option<ProviderKey>,
    pub(super) grant: Option<String>,
    pub(super) previous: Vec<ProviderKey>,
}

impl ActiveKeys {
    pub(super) fn record(&mut self, key: &ProviderKey, grant: &Option<String>) {
        self.grant.clone_from(grant);
        if self.current.as_ref() == Some(key) {
            return;
        }
        if let Some(prior) = self.current.replace(key.clone())
            && !self.previous.contains(&prior)
        {
            self.previous.push(prior);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_keeps_redaction_material_without_printing_keys() {
        let first = ProviderKey::new("first-fixture-key".into());
        let next = ProviderKey::new("second-fixture-key".into());
        let mut keys = ActiveKeys::default();
        keys.record(&first, &None);
        keys.record(&next, &None);
        keys.record(&next, &None);
        assert_eq!(keys.previous, vec![first]);
        assert_eq!(format!("{:?}", keys.previous), "[[REDACTED]]");
        assert_eq!(format!("{next:?}"), "[REDACTED]");
        assert_eq!(next.expose(), "second-fixture-key");
        assert_eq!(next.into_string(), "second-fixture-key");
    }
}
