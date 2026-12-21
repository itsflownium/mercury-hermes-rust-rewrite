//! Display notices and direct certificate prompts to the trust dialog.
use super::*;

impl Mercury {
    pub(super) fn error(&mut self, text: impl Into<String>) {
        let text = text.into();
        if let Some((_, origin)) = text.split_once("TLS_CERT_REQUIRED:")
            && let Some(root) = self
                .library
                .as_ref()
                .map(|library| library.root().to_owned())
            && let Some(prompt) = tls_prompt::load(&root, origin.trim())
        {
            self.tls_prompt = Some(prompt);
            return;
        }
        self.banner = Some(Banner {
            text,
            error: true,
            undo: None,
        });
    }
    pub(super) fn note(&mut self, text: impl Into<String>) {
        self.banner = Some(Banner {
            text: text.into(),
            error: false,
            undo: None,
        });
    }
    /// Dismiss the notice the press belongs to, leaving the other one in place.
    pub(super) fn dismiss(&mut self, message: Message) {
        if matches!(message, Message::DismissRecovery) {
            self.recovery_notice = None;
        } else {
            self.banner = None;
        }
    }
}
