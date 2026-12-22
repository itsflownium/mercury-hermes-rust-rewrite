//! Only the local edit validator may produce a preview. Execution retains the
//! original immutable proposal and repeats the normal observation checks.
use super::{Context, Operation, current_file, display, parse};
use anyhow::{Context as _, Result, ensure};
use serde_json::Value;
use std::{path::Path, time::Duration};

const MAX_PREVIEW: usize = 24 * 1024;
fn append(out: &mut String, path: &Path, before: &str, after: &str) -> Result<()> {
    let label = display(path);
    ensure!(!label.chars().any(char::is_control), "Invalid preview path");
    ensure!(
        before.len() + after.len() <= 256 * 1024,
        "Preview input too large"
    );
    let diff = similar::TextDiff::configure()
        .timeout(Duration::from_millis(40))
        .diff_lines(before, after);
    // A partial observation may cover only the rows being replaced.
    let text = diff
        .unified_diff()
        .context_radius(0)
        .header(&format!("a/{label}"), &format!("b/{label}"))
        .to_string();
    ensure!(out.len() + text.len() <= MAX_PREVIEW, "Preview too large");
    out.push_str(&text);
    Ok(())
}
pub(crate) fn preview(name: &str, args: &Value, context: &Context) -> Result<String> {
    let mut out = String::new();
    match parse(name, args, context)? {
        Operation::Write { path, content } => {
            let original = current_file(context, &path, None)?
                .map(|(bytes, _)| bytes)
                .unwrap_or_default();
            append(&mut out, &path, std::str::from_utf8(&original)?, &content)?;
        }
        Operation::Patch(targets) => {
            for (path, file) in targets {
                let (original, _) =
                    current_file(context, &path, Some(&file))?.context("Missing file")?;
                let before = std::str::from_utf8(&original)?;
                let after = file.apply(before)?;
                append(&mut out, &path, before, &after)?;
            }
        }
        _ => anyhow::bail!("No edit to preview"),
    }
    ensure!(
        !out.is_empty() && out.lines().count() <= 300,
        "No compact preview available"
    );
    Ok(crate::privacy::redact_capture(&out, &[]))
}
