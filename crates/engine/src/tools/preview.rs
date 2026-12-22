//! Render only changed lines. A partial observation may exclude context.
use anyhow::{Result, ensure};
use std::time::Duration;

const MAX_PREVIEW: usize = 24 * 1024;
pub(super) fn append(out: &mut String, label: &str, before: &str, after: &str) -> Result<()> {
    ensure!(!label.chars().any(char::is_control), "Invalid preview path");
    ensure!(
        before.len() + after.len() <= 256 * 1024,
        "Preview input too large"
    );
    let diff = similar::TextDiff::configure()
        .timeout(Duration::from_millis(40))
        .diff_lines(before, after);
    let text = diff
        .unified_diff()
        .context_radius(0)
        .header(&format!("a/{label}"), &format!("b/{label}"))
        .to_string();
    ensure!(out.len() + text.len() <= MAX_PREVIEW, "Preview too large");
    out.push_str(&text);
    Ok(())
}
