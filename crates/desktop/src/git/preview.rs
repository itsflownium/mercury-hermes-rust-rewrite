//! Read-only, source-specific line totals and unified diff styling.
use super::{
    Change, Color, DiffMode, Element, Font, GitMessage, MAX_STATUS, Snapshot, args, checked, git,
    scoped_path, text, text_widget,
};
use iced::widget::{rich_text, row, span};
use std::{collections::BTreeMap, ffi::OsString};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Counts {
    pub added: usize,
    pub removed: usize,
}

/// Only trust complete records. A rename has an empty pathname field followed
/// by two NUL-delimited paths. Binary changes have "-" in the count fields.
fn parse(bytes: &[u8]) -> BTreeMap<String, Counts> {
    let mut records = bytes.split_inclusive(|b| *b == 0);
    let mut result = BTreeMap::new();
    while let Some(record) = records.next().and_then(|r| r.strip_suffix(&[0])) {
        let mut fields = record.splitn(3, |b| *b == b'\t');
        let added = fields.next().unwrap_or_default();
        let removed = fields.next().unwrap_or_default();
        let Some(mut path) = fields.next() else {
            continue;
        };
        if path.is_empty() {
            records.next();
            let Some(destination) = records.next().and_then(|r| r.strip_suffix(&[0])) else {
                break;
            };
            path = destination;
        }
        let number = |field| std::str::from_utf8(field).ok()?.parse::<usize>().ok();
        if let (Ok(path), Some(added), Some(removed)) =
            (std::str::from_utf8(path), number(added), number(removed))
        {
            result.insert(path.to_owned(), Counts { added, removed });
        }
    }
    result
}

/// One bounded Git call per source, never one per file. Limit the argument
/// list on Windows too. Missing numbers leave the original file row intact.
fn totals(snapshot: &Snapshot, mode: DiffMode) -> Result<BTreeMap<String, Counts>, String> {
    let mut options = args(&[
        "diff",
        "--numstat",
        "-z",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--ignore-submodules=all",
    ]);
    if mode == DiffMode::Staged {
        options.push(OsString::from("--cached"));
    }
    options.push(OsString::from("--"));
    let mut bytes = 0;
    for change in &snapshot.changes {
        if change.untracked()
            || (change.default_source() != mode && !change.has_both_diff_sources())
        {
            continue;
        }
        let Ok(path) = scoped_path(snapshot, &change.path) else {
            continue;
        };
        let original = change
            .original
            .as_deref()
            .and_then(|old| scoped_path(snapshot, old).ok());
        let length =
            change.path.len() + 3 + original.as_ref().map_or(0, |old| old.as_os_str().len() + 3);
        if bytes + length > 12_000 {
            break;
        }
        bytes += length;
        options.push(path.into_os_string());
        if let Some(old) = original {
            options.push(old.into_os_string());
        }
    }
    if bytes == 0 {
        return Ok(BTreeMap::new());
    }
    let output = checked(git(
        &snapshot.repo,
        &snapshot.filter_prefixes,
        &options,
        MAX_STATUS,
    )?)?;
    Ok(parse(&output.bytes))
}

pub(super) fn load_counts(snapshot: &mut Snapshot) {
    let working = totals(snapshot, DiffMode::WorkingTree).unwrap_or_default();
    let staged = totals(snapshot, DiffMode::Staged).unwrap_or_default();
    for change in &mut snapshot.changes {
        change.working_counts = working.get(&change.path).copied();
        change.staged_counts = staged.get(&change.path).copied();
    }
}

impl Change {
    pub(super) fn default_source(&self) -> DiffMode {
        if self.staged() {
            DiffMode::Staged
        } else {
            DiffMode::WorkingTree
        }
    }

    pub(super) fn counts(&self, mode: DiffMode) -> Option<Counts> {
        match mode {
            DiffMode::Staged => self.staged_counts,
            DiffMode::WorkingTree => self.working_counts,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Header,
    Addition,
    Deletion,
    Context,
}

impl Kind {
    fn color(self, dark: bool) -> Option<Color> {
        let (r, g, b) = match (self, dark) {
            (Self::Addition, true) => (87, 211, 126),
            (Self::Addition, false) => (18, 111, 53),
            (Self::Deletion, true) => (255, 130, 125),
            (Self::Deletion, false) => (178, 35, 48),
            (Self::Header, true) => (121, 188, 255),
            (Self::Header, false) => (19, 91, 156),
            (Self::Context, _) => return None,
        };
        Some(Color::from_rgb8(r, g, b))
    }
}

pub(super) fn badge(counts: Counts, dark: bool) -> Element<'static, GitMessage> {
    row![
        text(format!("+{}", counts.added))
            .size(10)
            .color_maybe(Kind::Addition.color(dark)),
        text(format!("−{}", counts.removed))
            .size(10)
            .color_maybe(Kind::Deletion.color(dark))
    ]
    .spacing(4)
    .into()
}

fn classify(line: &str, in_hunk: &mut bool) -> Kind {
    if line.starts_with("diff --git ") {
        *in_hunk = false;
        Kind::Header
    } else if line.starts_with("@@ ") {
        *in_hunk = true;
        Kind::Header
    } else if *in_hunk && line.starts_with('+') {
        Kind::Addition
    } else if *in_hunk && line.starts_with('-') {
        Kind::Deletion
    } else {
        Kind::Context
    }
}

/// Group adjacent colors, with a bound on widgets for adversarial diffs.
/// The entire remaining preview stays visible when the span budget is spent.
fn runs(preview: &str) -> Vec<(Kind, &str)> {
    let mut result = Vec::new();
    let mut in_hunk = false;
    let mut previous = Kind::Context;
    let (mut start, mut offset) = (0, 0);
    for line in preview.split_inclusive('\n') {
        let kind = classify(line, &mut in_hunk);
        if previous != kind {
            if offset > start {
                result.push((previous, &preview[start..offset]));
            }
            start = offset;
            if result.len() >= 2048 {
                previous = Kind::Context;
                break;
            }
            previous = kind;
        }
        offset += line.len();
    }
    result.push((previous, &preview[start..]));
    result
}

pub(super) fn render(preview: &str, dark: bool) -> Element<'_, GitMessage> {
    let spans: Vec<_> = runs(preview)
        .into_iter()
        .map(|(kind, line)| {
            let piece = span::<(), Font>(line);
            match kind.color(dark) {
                Some(color) => piece.color(color),
                None => piece,
            }
        })
        .collect();
    rich_text(spans)
        .font(Font::MONOSPACE)
        .size(11)
        .wrapping(text_widget::Wrapping::None)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_records_are_literal_and_complete() {
        let stats = parse(b"1\t4\ta\tb\0-\t-\tbinary\x002\t3\t\0old\0renamed\x005\t6\ttruncated");
        assert_eq!(stats.len(), 2);
        assert_eq!(
            stats["a\tb"],
            Counts {
                added: 1,
                removed: 4
            }
        );
        assert_eq!(
            stats["renamed"],
            Counts {
                added: 2,
                removed: 3
            }
        );
    }

    #[test]
    fn headers_are_not_edits_and_content_can_start_with_triple_signs() {
        let diff = "--- a/name\n+++ b/name\n@@ -1 +1 @@\n---old\n+++new\n+also\n context\n";
        let parts = runs(diff);
        assert_eq!(parts[0].0, Kind::Context);
        assert_eq!(parts[2], (Kind::Deletion, "---old\n"));
        assert_eq!(parts[3], (Kind::Addition, "+++new\n+also\n"));
        for dark in [true, false] {
            assert_ne!(Kind::Addition.color(dark), Kind::Deletion.color(dark));
        }
        let long = format!("@@ -1 +1 @@\n{}end", "-a\n+b\n".repeat(6000));
        let pieces = runs(&long);
        assert!(pieces.len() <= 2049);
        assert_eq!(pieces.iter().map(|(_, s)| *s).collect::<String>(), long);
    }
}
