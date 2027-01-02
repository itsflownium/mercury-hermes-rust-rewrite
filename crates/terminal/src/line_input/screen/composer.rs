//! Measure the editable prefix in terminal cells, including when the cursor
//! is between a base character and a combining mark.
use super::{Editor, Theme, short};
use std::collections::VecDeque;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) struct Composer {
    pub lines: Vec<String>,
    pub x: usize,
    pub y: usize,
}

// Retain only the rows that can reach the cursor viewport. Recycle the
// oldest row's allocation while scanning a long draft before the cursor.
fn push_row(lines: &mut VecDeque<String>, row: &mut String, count: usize) {
    let mut spare = if lines.len() == count {
        lines.pop_front().unwrap()
    } else {
        String::new()
    };
    spare.clear();
    lines.push_back(std::mem::replace(row, spare));
}

fn viewport(lines: VecDeque<String>, position: (usize, usize)) -> Composer {
    Composer {
        lines: lines.into(),
        x: position.0,
        y: position.1,
    }
}

fn wrapped(text: &str, cursor: usize, limit: usize, count: usize) -> Composer {
    let mut lines = VecDeque::new();
    let mut row = String::new();
    let mut cells = 0;
    let mut rows = 0;
    // Once set, the cursor's own row is complete by the time a row is pushed.
    let mut position: Option<(usize, usize)> = None;
    for (i, part) in text.grapheme_indices(true) {
        let cluster = if part == "\t" { "    " } else { part };
        let w = if cluster == "\n" { 0 } else { cluster.width() };
        if cells + w > limit && cells > 0 {
            push_row(&mut lines, &mut row, count);
            rows += 1;
            if let Some(position) = position.filter(|_| rows >= count) {
                return viewport(lines, position);
            }
            cells = 0;
        }
        if (i..i + part.len()).contains(&cursor) {
            let inside = usize::from(cursor > i) * w;
            position = Some(((cells + inside).min(limit), rows));
        }
        if cluster == "\n" {
            push_row(&mut lines, &mut row, count);
            rows += 1;
            if let Some(position) = position.filter(|_| rows >= count) {
                return viewport(lines, position);
            }
            cells = 0;
        } else if w <= limit {
            row.push_str(cluster);
            cells += w;
        }
    }
    if cursor == text.len() {
        position = Some((cells, rows));
    }
    push_row(&mut lines, &mut row, count);
    viewport(lines, position.unwrap_or((0, 0)))
}

pub(super) fn render(
    editor: &Editor,
    width: usize,
    height: usize,
    theme: &Theme,
    busy: bool,
    profile: &str,
) -> Composer {
    let prompt = if width >= 90 && profile != "default" {
        format!("{} ❯ ", short(profile, 18))
    } else {
        "❯ ".into()
    };
    let indent = prompt.width().min(width.saturating_sub(1));
    let limit = width.saturating_sub(indent + 1).max(1);
    let count = (height / 3).clamp(1, 8);
    let mut content = wrapped(&editor.text, editor.cursor, limit, count);
    let start = (content.y + 1).saturating_sub(count);
    content.y -= start;
    content.x = (content.x + indent).min(width.saturating_sub(1));
    let hint = if busy {
        "Esc to interrupt · /queue a follow-up"
    } else {
        "Type a message or / for commands"
    };
    content.lines = content
        .lines
        .iter()
        .take(count)
        .enumerate()
        .map(|(i, text)| {
            let lead = if i == 0 && start == 0 {
                theme.text(&super::clip(&prompt, indent))
            } else {
                " ".repeat(indent)
            };
            let body = if editor.text.is_empty() {
                theme.muted(&super::clip(hint, limit))
            } else if editor.text.starts_with('/') {
                theme.accent(text)
            } else {
                theme.text(text)
            };
            format!("{lead}{body}")
        })
        .collect();
    content
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_draft_viewport_keeps_only_cursor_rows_and_preserves_wrap_edges() {
        let text = "ab\n".repeat(10_000);
        let c = wrapped(&text, text.len(), 2, 3);
        assert_eq!(c.lines, ["ab", "ab", ""]);
        assert_eq!((c.x, c.y), (0, 10_000));
        let c = wrapped(&text, 0, 2, 3);
        assert_eq!(c.lines, ["ab", "ab", "ab"]);
        assert_eq!((c.x, c.y), (0, 0));
        let c = wrapped("abcde", 2, 2, 1);
        assert_eq!(c.lines, ["cd"]);
        assert_eq!((c.x, c.y), (0, 1));
        let c = wrapped("界\u{301}\t\n🍓x", 3, 2, 1);
        assert_eq!(c.lines, ["界\u{301}"]);
        assert_eq!((c.x, c.y), (2, 0));
        let c = wrapped("a\n", 1, 1, 1);
        assert_eq!(c.lines, ["a"]);
        assert_eq!((c.x, c.y), (1, 0));
    }

    #[test]
    fn wrap_keeps_unicode_cursor_on_the_right_row() {
        assert_eq!(wrapped("界a", 3, 1, 8).lines, ["a"]);
        let text = "a界b\n🍓c";
        let c = wrapped(text, 4, 3, 8);
        assert_eq!(c.lines, ["a界", "b", "🍓c"]);
        assert_eq!((c.x, c.y), (0, 1));
        let c = wrapped(text, text.len(), 3, 8);
        assert_eq!((c.x, c.y), (3, 2));
        assert_eq!(wrapped("界\u{301}", 3, 2, 8).x, 2);
        assert_eq!(wrapped("a\tb", 2, 5, 8).lines, ["a    ", "b"]);
        assert_eq!(wrapped("x\n", 2, 1, 8).lines, ["x", ""]);
    }
}
