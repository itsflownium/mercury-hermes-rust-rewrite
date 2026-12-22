//! Controls for fenced code in assistant replies. Text stays borrowed until
//! the user actually asks to put a block on the clipboard.
use super::{Message, Palette, icon, markdown, panel, quiet_button, text, tr};
use iced::{
    Alignment, Color, Element, Fill, Task,
    widget::{Space, button, column, container, rich_text, row, scrollable, span, text as rich},
};
use std::{collections::BTreeSet, sync::LazyLock, time::Duration};

const PREVIEW: usize = 16;
const FOLD_AFTER: usize = 24;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct Block {
    pub epoch: u64,
    pub turn: usize,
    pub entry: usize,
    pub ordinal: usize,
}

#[derive(Clone)]
pub(crate) enum Action {
    Copy(Block, String),
    Clear(u64),
    Toggle(Block),
}

#[derive(Default)]
pub(crate) struct State {
    expanded: BTreeSet<Block>,
    copied: Option<Block>,
    sequence: u64,
}

impl State {
    pub(crate) fn update(&mut self, action: Action, epoch: u64) -> Task<Message> {
        match action {
            Action::Copy(block, code) if block.epoch == epoch => {
                self.sequence = self.sequence.wrapping_add(1);
                self.copied = Some(block);
                let request = self.sequence;
                return Task::batch([
                    iced::clipboard::write(code),
                    Task::perform(
                        async { tokio::time::sleep(Duration::from_secs(2)).await },
                        move |_| Message::CodeBlock(Action::Clear(request)),
                    ),
                ]);
            }
            Action::Clear(request) if request == self.sequence => self.copied = None,
            Action::Toggle(block) if block.epoch == epoch => {
                self.expanded.retain(|old| old.epoch == epoch);
                if !self.expanded.remove(&block) {
                    self.expanded.insert(block);
                }
            }
            _ => {}
        }
        Task::none()
    }
}

fn language_label(info: Option<&str>) -> &str {
    info.and_then(|s| s.split_whitespace().next())
        .filter(|s| {
            s.len() <= 24
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"#+.-_".contains(&c))
        })
        .unwrap_or_else(|| tr("Code"))
}

fn displayed(code: &str, expanded: bool) -> (&str, bool) {
    let mut rows = code.split_inclusive('\n');
    let boundary: usize = rows.by_ref().take(PREVIEW).map(str::len).sum();
    let long = rows.nth(FOLD_AFTER - PREVIEW).is_some();
    if long && !expanded {
        (&code[..boundary], true)
    } else {
        (code, long)
    }
}

pub(super) fn view<'a>(
    state: &State,
    key: Block,
    settings: markdown::Settings,
    language: Option<&'a str>,
    code: &'a str,
    palette: Palette,
    dark: bool,
) -> Element<'a, Message> {
    let expanded = state.expanded.contains(&key);
    let (visible, long) = displayed(code, expanded);
    let copied = state.copied == Some(key);
    let label = language_label(language);
    let mut header = row![
        text(label)
            .font(settings.style.code_block_font)
            .size(11)
            .color(palette.muted),
        Space::new().width(Fill)
    ]
    .align_y(Alignment::Center)
    .spacing(6);
    if long {
        header = header.push(
            button(
                text(if expanded {
                    tr("Collapse")
                } else {
                    tr("Expand code")
                })
                .size(11),
            )
            .style(quiet_button)
            .padding([4, 6])
            .on_press(Message::CodeBlock(Action::Toggle(key))),
        );
    }
    let copy = button(
        row![
            icon(if copied { "check" } else { "copy" }, 12, palette.muted),
            text(if copied {
                tr("Copied")
            } else {
                tr("Copy code")
            })
            .size(11)
        ]
        .align_y(Alignment::Center)
        .spacing(5),
    )
    .on_press_with(move || Message::CodeBlock(Action::Copy(key, code.to_owned())))
    .padding([4, 6])
    .style(quiet_button);
    let header = container(header.push(copy)).padding([4, 8]);
    let source = rich_text(highlight(visible, label, dark))
        .font(settings.style.code_block_font)
        .size(settings.code_size)
        .wrapping(rich::Wrapping::None);
    let body = scrollable(container(source).padding([8, 12])).direction(
        scrollable::Direction::Horizontal(scrollable::Scrollbar::default().width(6)),
    );
    container(column![header, body].width(Fill))
        .style(move |_| panel(palette.card, 7.0, Some(palette.border)))
        .into()
}

// A small lexical pass for common languages. Always retain every byte of
// unfamiliar code and switch to plain text once the highlighting budget is hit.
fn highlight<'a>(code: &'a str, language: &str, dark: bool) -> Vec<rich::Span<'a>> {
    static TOKENS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r#"(?m)"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|//[^\n]*|#[^\n]*|\b(?:as|async|await|break|case|class|const|continue|def|else|enum|export|false|fn|for|from|function|if|impl|import|in|let|loop|match|mod|move|mut|null|pub|return|self|static|struct|true|type|use|var|while|yield|True|False|None|\d+)\b"#
    ).expect("constant code token pattern")
    });
    let lang = language.to_ascii_lowercase();
    let hash = matches!(
        lang.as_str(),
        "py" | "python" | "sh" | "bash" | "zsh" | "toml" | "yaml" | "yml"
    );
    if code.len() > 32 * 1024
        || !(hash
            || matches!(
                lang.as_str(),
                "rust"
                    | "rs"
                    | "js"
                    | "javascript"
                    | "ts"
                    | "typescript"
                    | "json"
                    | "go"
                    | "c"
                    | "cpp"
                    | "java"
            ))
    {
        return vec![span(code)];
    }
    let mut pieces = Vec::new();
    let mut start = 0;
    for token in TOKENS.find_iter(code).take(512) {
        let value = token.as_str();
        let rgb = match value.as_bytes()[0] {
            b'#' if !hash => continue,
            b'/' if hash => continue,
            b'#' | b'/' => {
                if dark {
                    (143, 158, 173)
                } else {
                    (87, 100, 111)
                }
            }
            b'"' | b'\'' => {
                if dark {
                    (143, 214, 153)
                } else {
                    (14, 105, 62)
                }
            }
            b'0'..=b'9' => {
                if dark {
                    (255, 184, 108)
                } else {
                    (146, 77, 11)
                }
            }
            _ => {
                if dark {
                    (175, 168, 255)
                } else {
                    (102, 58, 168)
                }
            }
        };
        if token.start() > start {
            pieces.push(span(&code[start..token.start()]));
        }
        pieces.push(span(value).color(Color::from_rgb8(rgb.0, rgb.1, rgb.2)));
        start = token.end();
    }
    if start < code.len() || pieces.is_empty() {
        pieces.push(span(&code[start..]));
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mercury;
    use crate::interaction_tests::{click_label, element_texts, isolated_ui_test};

    #[test]
    fn fenced_code_controls_target_one_block_and_copy_the_whole_source() {
        isolated_ui_test(|| {
            let (mut app, _) = Mercury::new();
            let source = "let text = \"你好\";\n".repeat(28);
            app.history.turns = vec![mercury_engine::Turn {
                prompt: "sample".into(),
                message_times: vec![],
                attachments: vec![],
                context: String::new(),
                model: "fixture".into(),
                entries: vec![mercury_engine::Entry::Assistant {
                    text: format!("Intro\n\n```rust\n{source}```\n\n```txt\nsecond\n```\n"),
                    continuation: None,
                    calls: vec![],
                }],
                status: mercury_engine::Status::Complete,
            }];
            app.rebuild_markdown();
            let labels = element_texts(app.transcript(false));
            assert_eq!(
                labels.iter().filter(|s| s.as_str() == "Copy code").count(),
                2
            );
            assert!(labels.iter().any(|s| s == "rust"));
            let copies = click_label(app.transcript(false), "Copy code");
            let copy = copies
                .into_iter()
                .find(|m| matches!(m,Message::CodeBlock(Action::Copy(_,s)) if s==&source))
                .expect("copy must contain the hidden lines, without the fence");
            assert!(!format!("{copy:?}").contains("你好"));
            // Inspect and dispatch the action without running a real clipboard task.
            let _ = app.update(copy);
            assert_eq!(
                element_texts(app.transcript(false))
                    .iter()
                    .filter(|s| s.as_str() == "Copied")
                    .count(),
                1
            );
            let toggles = click_label(app.transcript(false), "Expand code");
            for message in toggles {
                let _ = app.update(message);
            }
            assert!(
                element_texts(app.transcript(false))
                    .iter()
                    .any(|s| s == "Collapse")
            );
        });
    }

    #[test]
    fn rendering_preserves_unicode_and_line_endings_even_when_highlighting_is_bounded() {
        let line = "fn hello() { let message = \"你好\"; } // hi\r\n";
        for code in [line.to_string(), line.repeat(600), line.repeat(900)] {
            let spans = highlight(&code, "rust", true);
            assert_eq!(
                spans.iter().map(|s| s.text.as_ref()).collect::<String>(),
                code
            );
            assert!(spans.len() <= 1025);
        }
        assert!(
            highlight(line, "rust", false)
                .iter()
                .any(|span| span.color.is_some())
        );
        assert_eq!(highlight(line, "unknown", false).len(), 1);
        assert_eq!(language_label(Some("rust ignore")), "rust");
        assert_eq!(language_label(Some("x\u{202e}y")), tr("Code"));
    }

    #[test]
    fn only_long_blocks_fold_and_the_full_source_remains_available() {
        let line = "多字节\n";
        let source = line.repeat(25);
        assert_eq!(displayed(&source, false).0, line.repeat(PREVIEW));
        assert_eq!(displayed(&source, true), (source.as_str(), true));
        assert!(!displayed(&line.repeat(24), false).1);
    }

    #[test]
    fn stale_copies_and_toggles_cannot_affect_a_new_chat() {
        let mut state = State::default();
        let key = Block {
            epoch: 1,
            turn: 2,
            entry: 0,
            ordinal: 0,
        };
        let _ = state.update(Action::Copy(key, "one".into()), 1);
        let _ = state.update(Action::Copy(key, "two".into()), 1);
        let _ = state.update(Action::Clear(1), 1);
        assert_eq!(state.copied, Some(key));
        let _ = state.update(Action::Clear(2), 1);
        let _ = state.update(Action::Copy(key, "old".into()), 2);
        let _ = state.update(Action::Toggle(key), 2);
        assert_eq!(state.copied, None);
        assert!(state.expanded.is_empty());
    }
}
