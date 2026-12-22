//! Bounded line matching and workspace-local ignore rules for native search.
use super::{Context, SearchArgs, read_text};
use anyhow::{Context as _, Result, ensure};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::{io::ErrorKind, path::Path};

const REGEX_BYTES: usize = 1024 * 1024;
const RULE_BYTES: usize = 256 * 1024;
const RULE_COUNT: usize = 2048;

pub(super) enum Matcher {
    Literal(String),
    Folded(String),
    Regex(regex::Regex),
}

impl Matcher {
    pub(super) fn compile(args: &SearchArgs) -> Result<Self> {
        if args.regex {
            ensure!(args.target == "content", "regex requires target=content");
            let matcher = regex::RegexBuilder::new(&args.pattern)
                .case_insensitive(!args.case_sensitive)
                .size_limit(REGEX_BYTES)
                .dfa_size_limit(REGEX_BYTES)
                .nest_limit(64)
                .build()
                .context("Invalid or oversized search regular expression")?;
            return Ok(Self::Regex(matcher));
        }
        Ok(if args.case_sensitive {
            Self::Literal(args.pattern.clone())
        } else {
            Self::Folded(args.pattern.to_lowercase())
        })
    }

    pub(super) fn matches(&self, line: &str) -> bool {
        match self {
            Self::Literal(needle) => line.contains(needle),
            Self::Folded(needle) => line.to_lowercase().contains(needle),
            Self::Regex(pattern) => pattern.is_match(line),
        }
    }
}

/// The walker visits a directory before its children. Only rules belonging to
/// the current ancestry stay live. Budgets cover the entire search.
pub(super) struct Filters {
    enabled: bool,
    levels: Vec<Gitignore>,
    bytes: usize,
    patterns: usize,
}

fn normalized(path: &Path) -> &Path {
    path.strip_prefix(".").unwrap_or(path)
}

impl Filters {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            levels: Vec::new(),
            bytes: 0,
            patterns: 0,
        }
    }

    pub(super) fn excluded(&self, path: &Path, directory: bool) -> bool {
        self.levels
            .iter()
            .rev()
            .find_map(|level| {
                let rule = level.matched(normalized(path), directory);
                (!rule.is_none()).then(|| rule.is_ignore())
            })
            .unwrap_or(false)
    }

    /// A search starting below the root must respect excluded ancestors too.
    pub(super) fn excludes_start(
        &mut self,
        context: &Context,
        path: &Path,
        directory: bool,
    ) -> Result<bool> {
        if !self.enabled {
            return Ok(false);
        }
        let mut parent = std::path::PathBuf::new();
        for part in normalized(path).components() {
            self.enter(context, &parent)?;
            parent.push(part);
            if self.excluded(&parent, parent != path || directory) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn enter(&mut self, context: &Context, path: &Path) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let base = normalized(path);
        self.levels.retain(|level| base.starts_with(level.path()));
        let file = base.join(".gitignore");
        let metadata = match context.dir.symlink_metadata(&file) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        if !metadata.is_file() {
            return Ok(());
        }
        ensure!(
            metadata.len() <= (RULE_BYTES - self.bytes) as u64,
            "Workspace ignore files exceed 256 KiB"
        );
        // Read through the same directory capability and checks as read_file.
        // Never consult the user's global git configuration or follow a symlink.
        let text = read_text(context, &file)?;
        self.bytes += text.len();
        ensure!(
            self.bytes <= RULE_BYTES,
            "Workspace ignore files exceed 256 KiB"
        );
        let mut builder = GitignoreBuilder::new(base);
        for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            self.patterns += 1;
            ensure!(
                self.patterns <= RULE_COUNT && line.len() <= 4096,
                "Workspace ignore rules exceed search limits"
            );
            builder.add_line(None, line).with_context(|| {
                format!("Invalid rule in {} on line {}", file.display(), index + 1)
            })?;
        }
        let level = builder.build()?;
        if !level.is_empty() {
            self.levels.push(level);
        }
        Ok(())
    }
}

pub(crate) fn previous_search_definition(saved: &super::Value, current: &super::Value) -> bool {
    let Some(definition) = super::tool_spec("search_files") else {
        return false;
    };
    let mut original = super::json!({"type":"function","function":definition});
    if original != *current {
        return false;
    }
    original["function"]["description"] = super::Value::from(
        "Search workspace UTF-8 file contents for a literal string, or find filenames using '*' and '?' wildcards. This native subset uses literal content matching, not regular expressions. Traversal, scanned bytes and results are bounded; generated/dependency directories and symlinks are skipped.",
    );
    let Some(fields) = original["function"]["parameters"]["properties"].as_object_mut() else {
        return false;
    };
    fields.remove("regex");
    fields.remove("respect_gitignore");
    *saved == original
}
