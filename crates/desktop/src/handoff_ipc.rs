//! Local delivery of protocol links to the first running desktop process.
use super::changes::{Changes, Interest};
use fs2::FileExt;
use iced::{Subscription, futures::SinkExt};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub(super) struct HandoffLock(File);

impl Drop for HandoffLock {
    fn drop(&mut self) {
        // A duplicate descriptor can keep the file open after this guard is dropped.
        let _ = FileExt::unlock(&self.0);
    }
}

pub(super) fn acquire(root: &Path) -> Option<HandoffLock> {
    fs::create_dir_all(root).ok()?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("mercury-handoff.lock"))
        .ok()?;
    file.try_lock_exclusive().ok()?;
    Some(HandoffLock(file))
}

pub(super) const LAUNCH: &str = "mercury://launch";

/// Only the authority identifies a launch request. Never forward its path or query.
pub(super) fn canonical_link(uri: &str) -> Option<&str> {
    if let Some((scheme, rest)) = uri.split_once("://")
        && scheme.eq_ignore_ascii_case("mercury")
        && rest
            .split(['/', '?', '#'])
            .next()?
            .eq_ignore_ascii_case("launch")
    {
        return Some(LAUNCH);
    }
    (uri.len() <= 4096 && uri.starts_with("mercury://gateway-sign-in?")).then_some(uri)
}

pub(super) fn argument_link(args: impl Iterator<Item = String>) -> Option<String> {
    let mut sign_in = None;
    for arg in args {
        match canonical_link(&arg) {
            Some(LAUNCH) => return Some(LAUNCH.to_owned()),
            Some(_) if sign_in.is_none() => sign_in = Some(arg),
            _ => {}
        }
    }
    sign_in
}

/// The browser sign-in link this launch was opened with. A launch request outranks it.
pub(super) fn sign_in_argument(args: impl Iterator<Item = String>) -> String {
    argument_link(args)
        .filter(|link| link != LAUNCH)
        .unwrap_or_default()
}

pub(super) fn send(root: &Path, uri: &str) -> Result<(), String> {
    let uri = canonical_link(uri).ok_or("Invalid Mercury link.")?;
    let queue = root.join("mercury-handoffs");
    fs::create_dir_all(&queue).map_err(|e| e.to_string())?;
    let id = uuid::Uuid::new_v4();
    let temporary = queue.join(format!("{id}.tmp"));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    file.write_all(uri.as_bytes()).map_err(|e| e.to_string())?;
    drop(file);
    fs::rename(temporary, queue.join(format!("{id}.uri"))).map_err(|e| e.to_string())
}

// Bound pending sign-in material even if many launches arrive together.
const BATCH_SIZE: usize = 16;

fn drain(queue: &Path) -> Vec<String> {
    let mut links = Vec::new();
    let Ok(entries) = fs::read_dir(queue) else {
        return links;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "uri")
            || !entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let mut value = String::new();
        let read = file.take(4097).read_to_string(&mut value);
        if fs::remove_file(path).is_ok()
            && read.is_ok()
            && value.len() <= 4096
            && let Some(link) = canonical_link(&value)
        {
            links.push(link.to_owned());
            if links.len() == BATCH_SIZE {
                break;
            }
        }
    }
    links
}

type Delivery = (PathBuf, String);

fn links(root: &Path) -> impl iced::futures::Stream<Item = Delivery> + use<> {
    let root = root.to_owned();
    iced::stream::channel(
        8,
        move |mut out: iced::futures::channel::mpsc::Sender<Delivery>| async move {
            let queue = root.join("mercury-handoffs");
            let mut changes = Changes::start(queue.clone(), Interest::Links).await;
            loop {
                let path = queue.clone();
                if let Ok(batch) = tokio::task::spawn_blocking(move || drain(&path)).await {
                    let full = batch.len() == BATCH_SIZE;
                    for uri in batch {
                        if out.send((root.clone(), uri)).await.is_err() {
                            return;
                        }
                    }
                    if full {
                        continue;
                    }
                }
                changes.changed().await;
            }
        },
    )
}

pub(super) fn subscription(library: Option<&mercury_library::Library>) -> Subscription<Delivery> {
    match library {
        Some(library) => Subscription::run_with(library.root().to_owned(), |root| links(root)),
        None => Subscription::none(),
    }
}

#[cfg(test)]
mod tests;
