//! Shared Unicode normalization for text and path comparisons.
use unicode_normalization::UnicodeNormalization;

/// Returns `text` normalized to Unicode NFC, composing decomposed accents.
pub fn nfc(text: &str) -> String {
    text.nfc().collect()
}

/// Comparable form of a file name or typed query: NFC + lowercase. macOS stores many names
/// decomposed (NFD) while keyboards type them composed, so a raw comparison misses accents and Hangul.
pub fn completion_key(text: &str) -> String {
    nfc(text).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nfc_composes_decomposed_accents() {
        assert_eq!(nfc("Cafe\u{301}"), "Caf\u{e9}");
        assert_eq!(nfc("plain"), "plain");
    }

    #[test]
    fn completion_key_ignores_case_and_composition_only() {
        assert_eq!(completion_key("RE\u{301}SUME\u{301}.pdf"), "r\u{e9}sum\u{e9}.pdf");
        assert_eq!(completion_key("R\u{c9}sum\u{e9}.PDF"), "r\u{e9}sum\u{e9}.pdf");
        assert_eq!(completion_key("Resume.pdf"), "resume.pdf");
    }
}
