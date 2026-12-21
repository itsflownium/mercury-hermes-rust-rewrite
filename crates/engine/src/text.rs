//! Shared text limits and Unicode normalization.
use unicode_normalization::UnicodeNormalization;

/// Maximum encoded size of a prompt admitted by the gateway.
pub const MAX_PROMPT_BYTES: usize = 262_144;

/// Text-only submissions require content. Count all bytes as received,
/// including leading and trailing whitespace.
pub fn valid_prompt(text: &str) -> bool {
    text.len() <= MAX_PROMPT_BYTES && !text.trim().is_empty()
}

/// Returns `text` normalized to Unicode NFC, composing decomposed accents.
pub fn nfc(text: &str) -> String {
    text.nfc().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_limits_count_utf8_and_keep_whitespace_in_the_budget() {
        assert!(!valid_prompt(" \t\n\u{2003}"));
        let exact = "🪐".repeat(MAX_PROMPT_BYTES / 4);
        assert!(valid_prompt(&exact));
        assert!(!valid_prompt(&format!("{exact} ")));
        assert!(!valid_prompt(&format!(" {exact}")));
    }

    #[test]
    fn nfc_composes_decomposed_accents() {
        assert_eq!(nfc("Cafe\u{301}"), "Caf\u{e9}");
        assert_eq!(nfc("plain"), "plain");
    }
}
