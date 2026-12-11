use super::*;
use cap_std::{ambient_authority, fs::Dir};
use hermes_engine::{Attachment, MAX_ATTACHMENTS, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENT_TOTAL_BYTES};
use std::path::Component;

pub(super) fn read(root: &Path, relative: &str) -> Result<Vec<u8>> {
    let path = Path::new(relative);
    ensure!(
        path.starts_with("attachments") && path.components().all(|part| matches!(part, Component::Normal(_))),
        "The attachment is outside the source attachment folder"
    );
    let profile = Dir::open_ambient_dir(root, ambient_authority())?;
    ensure!(
        profile.canonicalize(path)? == path && profile.symlink_metadata(path)?.is_file(),
        "Choose a regular file inside the source attachment folder"
    );
    let file = profile.open(path)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file() && metadata.len() <= MAX_ATTACHMENT_BYTES, "The attachment exceeds the native file limit");
    let mut data = Vec::new();
    file.take(MAX_ATTACHMENT_BYTES + 1).read_to_end(&mut data)?;
    Attachment::validate_bytes(path.file_name().and_then(|name| name.to_str()).context("Invalid attachment filename")?, &data)?;
    Ok(data)
}

pub(super) fn capture(
    root: &Path,
    directory: &Path,
    history: &mut hermes_engine::History,
    plan: &BTreeMap<String, String>,
    warnings: &mut Vec<String>,
) -> Result<HashSet<String>> {
    let mut captured = HashSet::new();
    for turn in &mut history.turns {
        let mut seen = HashSet::new();
        let mut total = 0;
        for relative in source_paths(&turn.prompt) {
            if !seen.insert(relative.clone()) { continue; }
            let file_name = Path::new(&relative).file_name().and_then(|name| name.to_str())
                .unwrap_or("source attachment");
            let Some(expected) = plan.get(&relative) else {
                warnings.push(format!("Recover {file_name} by attaching it from the source profile."));
                continue;
            };
            let Ok(data) = read(root, &relative) else {
                warnings.push(format!("Restore {file_name} to the source attachment folder, then review the import again."));
                continue;
            };
            if crate::native_backup::sha256(&data) != *expected {
                warnings.push(format!("Review {file_name} again after its source bytes changed."));
                continue;
            }
            if turn.attachments.len() >= MAX_ATTACHMENTS
                || total + data.len() > MAX_ATTACHMENT_TOTAL_BYTES
            {
                warnings.push(format!("Attach {file_name} manually to a new turn to keep the imported turn within its file limits."));
                continue;
            }
            turn.attachments.push(Attachment::capture_bytes(directory, file_name.to_owned(), &data)?);
            total += data.len();
            captured.insert(relative);
        }
    }
    Ok(captured)
}

fn source_paths(prompt: &str) -> impl Iterator<Item = String> {
    hermes_engine::references::parse(prompt).into_iter()
        .filter(|reference| reference.kind == "file")
        .map(|reference| reference.value.trim_matches(['"', '\'', '`']).replace('\\', "/"))
        .filter(|path| path.starts_with("attachments/"))
}

pub(super) fn already_captured(directory: &Path, plan: &BTreeMap<String, String>) -> Result<HashSet<String>> {
    if plan.is_empty() { return Ok(HashSet::new()); }
    let (history, _) = hermes_engine::read_conversation(directory)?;
    let mut captured = HashSet::new();
    for turn in history.turns {
        for path in source_paths(&turn.prompt) {
            let Some(digest) = plan.get(&path) else { continue };
            let Some(name) = Path::new(&path).file_name().and_then(|name| name.to_str()) else { continue };
            if turn.attachments.iter().any(|attachment| {
                attachment.name == name && attachment.data(directory).is_ok_and(|data| crate::native_backup::sha256(&data) == *digest)
            }) {
                captured.insert(path);
            }
        }
    }
    Ok(captured)
}
