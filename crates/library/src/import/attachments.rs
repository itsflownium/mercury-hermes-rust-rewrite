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
    let mut captured = HashMap::<String, (Attachment, usize)>::new();
    for turn in &mut history.turns {
        let mut seen = HashSet::new();
        let mut remaining = MAX_ATTACHMENT_TOTAL_BYTES;
        for relative in source_paths(&turn.prompt) {
            if !seen.insert(relative.clone()) { continue; }
            let file_name = Path::new(&relative).file_name().and_then(|name| name.to_str())
                .unwrap_or("source attachment").to_owned();
            let at_capacity = || format!("Attach {file_name} manually to a new turn to stay within the file limits.");
            if turn.attachments.len() >= MAX_ATTACHMENTS {
                warnings.push(at_capacity());
                continue;
            }
            let (attachment, size) = match captured.entry(relative) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let reviewed_bytes = plan.get(entry.key()).and_then(|expected| {
                        read(root, entry.key()).ok().filter(|data| crate::native_backup::sha256(data) == *expected)
                    });
                    let Some(data) = reviewed_bytes else {
                        warnings.push(format!("Recover {file_name} from the source profile and attach it to a new turn."));
                        continue;
                    };
                    if data.len() > remaining {
                        warnings.push(at_capacity());
                        continue;
                    }
                    let stored = Attachment::capture_bytes(directory, file_name.clone(), &data)?;
                    entry.insert((stored, data.len()))
                }
            };
            if *size > remaining {
                warnings.push(at_capacity());
                continue;
            }
            turn.attachments.push(attachment.clone());
            remaining -= *size;
        }
    }
    Ok(captured.into_keys().collect())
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
            if captured.contains(&path) { continue; }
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
