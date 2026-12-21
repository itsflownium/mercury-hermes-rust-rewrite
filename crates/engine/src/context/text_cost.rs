//! Approximate text cost in quarter tokens. Keep this independent of provider
//! billing totals, which may include cached prefixes and hidden system text.

const BLOCK: usize = 1024;
const SAMPLES: usize = 8;

fn weight(ch: char) -> usize {
    match ch {
        x if x.is_ascii_punctuation() => 2,
        '\u{3040}'..='\u{30ff}'  // Hiragana and Katakana
        | '\u{3400}'..='\u{4dbf}' // Han extension A
        | '\u{4e00}'..='\u{9fff}'
        | '\u{ac00}'..='\u{d7a3}' // Hangul
        | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{323af}' => 4,
        '\u{1f000}'..='\u{1faff}' => 6,
        _ => ch.len_utf8(),
    }
}

fn exact(text: &str) -> usize {
    text.chars().map(weight).sum()
}

// Very large tool results may be re-estimated for each model request. Sample
// across the entire string, including both ends, with a byte-based lower bound.
pub(super) fn units(text: &str) -> usize {
    if text.len() <= BLOCK * SAMPLES {
        return exact(text);
    }
    let mut measured = 0;
    let mut bytes = 0;
    for i in 0..SAMPLES {
        let offset = (text.len() - BLOCK) / (SAMPLES - 1) * i;
        let from = if i == SAMPLES - 1 {
            text.len() - BLOCK
        } else {
            offset
        };
        let sample = &text[text.ceil_char_boundary(from)..text.floor_char_boundary(from + BLOCK)];
        measured += exact(sample);
        bytes += sample.len();
    }
    let extra = (measured - bytes) as u128 * text.len() as u128 / bytes as u128;
    text.len().saturating_add(extra as usize)
}

pub(super) fn tokens(text: &str) -> usize {
    units(text).div_ceil(4)
}

/// Split the actual summarizer input in one pass, preserving whole scalars
/// even when a test budget is smaller than a single character.
pub(super) fn parts(mut text: &str, room: usize) -> impl Iterator<Item = (&str, usize)> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut used = 0;
        let mut end = 0;
        for ch in text.chars() {
            let cost = weight(ch);
            if end != 0 && used + cost > room {
                break;
            }
            used += cost;
            end += ch.len_utf8();
        }
        let (part, rest) = text.split_at(end);
        text = rest;
        Some((part, used))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_preserve_prose_and_budget_for_symbols_and_scripts() {
        assert_eq!(tokens(""), 0);
        assert_eq!(tokens("some simple text"), 4);
        assert_eq!(tokens("你好日本かな한글"), 8);
        assert_eq!(tokens("🚀🚀"), 3);
        assert!(tokens(r#"{"a":[0,1,2]}"#) > tokens("abcdefghijklm"));
        assert_eq!(tokens(&"x".repeat(100_000)), 25_000);
        assert_eq!(tokens(&"字".repeat(100_000)), 100_000);
        assert_eq!(tokens(&"!".repeat(100_000)), 50_000);
    }

    #[test]
    fn summarizer_chunks_preserve_text_and_stay_in_budget() {
        let text = "hello, 🌏 世界!\n".repeat(1024);
        for room in [1, 6, 11, 128, 4096] {
            let mut restored = String::new();
            for (part, used) in parts(&text, room) {
                assert!(!part.is_empty());
                assert!(used <= room || part.chars().count() == 1);
                assert_eq!(used, exact(part));
                restored.push_str(part);
            }
            assert_eq!(restored, text);
        }
    }
}
