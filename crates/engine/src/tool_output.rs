//! A lossy preview of foreground output. The normal capture remains authoritative.
use crate::{Event, privacy};
use async_channel::{Sender, WeakSender};
use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone)]
struct Channel {
    events: WeakSender<Event>,
    id: String,
    secrets: Arc<Vec<String>>,
}
tokio::task_local! {static PREVIEW:Channel;}
pub(super) async fn with_preview<T>(
    call: &crate::ToolCall,
    events: &Sender<Event>,
    provider: &crate::Config,
    work: impl Future<Output = T>,
) -> T {
    if call.name != "terminal" {
        return work.await;
    }
    let secrets = provider.credential_values().map(str::to_owned).collect();
    scope(events, &call.id, secrets, work).await
}

async fn scope<T>(
    events: &Sender<Event>,
    id: &str,
    secrets: Vec<String>,
    work: impl Future<Output = T>,
) -> T {
    PREVIEW
        .scope(
            Channel {
                events: events.downgrade(),
                id: id.into(),
                secrets: Arc::new(secrets),
            },
            work,
        )
        .await
}

pub(super) struct Pipe {
    channel: Channel,
    stderr: bool,
    remaining: usize,
    next: Instant,
    line: Vec<u8>,
    skip: bool,
}
impl Pipe {
    pub fn new(background: bool, stderr: bool) -> Option<Self> {
        if background {
            return None;
        }
        Some(Self {
            channel: PREVIEW.try_with(Clone::clone).ok()?,
            stderr,
            remaining: 8192,
            next: Instant::now(),
            line: vec![],
            skip: false,
        })
    }
    pub fn push(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.remaining == 0 {
                return;
            }
            if b == b'\n' {
                self.flush();
                self.skip = false;
            } else if self.line.len() >= 1024 {
                self.skip = true;
            } else if !self.skip {
                self.line.push(b);
            }
        }
    }
    pub fn flush(&mut self) {
        let line = std::mem::take(&mut self.line);
        if self.skip || line.is_empty() || Instant::now() < self.next {
            return;
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            return;
        };
        let Some(events) = self.channel.events.upgrade() else {
            return;
        };
        let protected: Vec<_> = self.channel.secrets.iter().map(String::as_str).collect();
        let clean: String = text.chars().filter(|c| !c.is_control()).collect();
        let safe = privacy::redact_capture(&clean, &protected);
        if safe.is_empty() || safe.len() > self.remaining {
            return;
        }
        self.remaining -= safe.len();
        self.next = Instant::now() + Duration::from_millis(125);
        // Never wait on the UI or consume the final slot required by control events.
        if events
            .capacity()
            .is_some_and(|limit| limit <= events.len() + 1)
        {
            return;
        }
        let _ = events.try_send(Event::ToolOutput {
            id: self.channel.id.clone(),
            stderr: self.stderr,
            text: safe,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn split_credentials_and_slow_consumers_never_block_drain() {
        let (tx, rx) = async_channel::bounded(2);
        scope(&tx, "one", vec!["synthetic-secret".into()], async {
            assert!(Pipe::new(true, false).is_none());
            let mut pipe = Pipe::new(false, true).unwrap();
            pipe.push(b"done synthetic-");
            assert!(rx.is_empty());
            pipe.push(b"secret\r\n");
            assert_eq!(rx.len(), 1);
            pipe.next = Instant::now();
            pipe.push(b"must drop\n");
            assert_eq!(rx.len(), 1);
            let Event::ToolOutput { text, stderr, id } = rx.try_recv().unwrap() else {
                panic!("wrong event")
            };
            assert!(stderr && id == "one" && text.contains("done") && !text.contains("synthetic"));
            pipe.next = Instant::now();
            pipe.push(&[b'x'; 1025]);
            pipe.push(b"discarded tail\n");
            assert!(rx.is_empty());
        })
        .await;
    }
}
