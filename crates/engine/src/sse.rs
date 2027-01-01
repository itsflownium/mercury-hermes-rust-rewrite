//! The provider and MCP clients consume only the type and data of each server-sent event.
use anyhow::{Result, anyhow};
use futures_util::{Stream, StreamExt};

pub(crate) struct Event {
    pub event: String,
    pub data: String,
}

pub(crate) struct Events<S, B> {
    chunks: S,
    pending: Option<B>,
    unread: std::ops::Range<usize>,
    first_line: bool,
    after_cr: bool,
}

impl<S, B: AsRef<[u8]>> Events<S, B>
where
    S: Stream<Item = Result<B>> + Unpin,
{
    pub fn new(chunks: S) -> Self {
        Self {
            chunks,
            pending: None,
            unread: 0..0,
            first_line: true,
            after_cr: false,
        }
    }

    pub async fn next(&mut self) -> Result<Option<Event>> {
        let mut name = String::new();
        let mut data = String::new();
        let mut line = Vec::new();
        loop {
            let pending = self.pending.as_ref().map(AsRef::as_ref).unwrap_or_default();
            // The iterator advances before a frame can return to the caller.
            for index in self.unread.by_ref() {
                let byte = pending[index];
                if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                    continue;
                }
                if !matches!(byte, b'\r' | b'\n') {
                    line.push(byte);
                    continue;
                }
                self.after_cr = byte == b'\r';
                let text = decode(&line)?;
                let text = if std::mem::take(&mut self.first_line) {
                    text.strip_prefix('\u{feff}').unwrap_or(text)
                } else {
                    text
                };
                if text.is_empty() {
                    if data.pop().is_some() {
                        return Ok(Some(Event { event: name, data }));
                    }
                    name.clear();
                } else {
                    let (field, value) = text.split_once(':').unwrap_or((text, ""));
                    let value = value.strip_prefix(' ').unwrap_or(value);
                    match field {
                        "event" => name = value.to_owned(),
                        "data" => {
                            data.push_str(value);
                            data.push('\n');
                        }
                        _ => {}
                    }
                }
                line.clear();
            }
            self.pending = None;
            let Some(chunk) = self.chunks.next().await else {
                // Never dispatch a partial event when the connection closes.
                decode(&line)?;
                return Ok(None);
            };
            let chunk = chunk?;
            self.unread = 0..chunk.as_ref().len();
            self.pending = Some(chunk);
        }
    }
}

fn decode(line: &[u8]) -> Result<&str> {
    std::str::from_utf8(line)
        .map_err(|_| anyhow!("Stream interrupted or contained invalid event framing"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    #[tokio::test]
    async fn framing_is_independent_of_byte_boundaries() {
        let input = "\u{feff}event: error\r\ndata:  one:two\r\ndata: 中文\r\n\r\n: comment\revent: ignore\r\rdata\n\ndata: \u{feff}end\n\n";
        for size in 1..=input.len() {
            let mut events = Events::new(stream::iter(input.as_bytes().chunks(size).map(Ok)));
            let first = events.next().await.unwrap().unwrap();
            assert_eq!(first.event, "error");
            assert_eq!(first.data, " one:two\n中文");
            let empty = events.next().await.unwrap().unwrap();
            assert!(empty.event.is_empty() && empty.data.is_empty());
            assert_eq!(events.next().await.unwrap().unwrap().data, "\u{feff}end");
            assert!(events.next().await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn consecutive_frames_advance_past_empty_chunks_and_split_crlf() {
        let chunks = ["", "data: a\r\n\r", "", "\ndata: b\n\ndata: c\n\n", ""];
        let mut events = Events::new(stream::iter(chunks.map(Ok)));
        for expected in ["a", "b", "c"] {
            assert_eq!(events.next().await.unwrap().unwrap().data, expected);
        }
        assert!(events.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn each_empty_event_consumes_a_frame_before_the_next_reply() {
        let chunks = ["event: error\ndata:\r\n\r", "\ndata\n\ndata: reply\n\n"];
        let mut events = Events::new(stream::iter(chunks.map(Ok)));
        for (kind, data) in [("error", ""), ("", ""), ("", "reply")] {
            let event = events.next().await.unwrap().unwrap();
            assert_eq!((event.event.as_str(), event.data.as_str()), (kind, data));
        }
        assert!(events.next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn a_chunk_is_retained_until_its_pending_events_are_consumed() {
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        struct Chunk { bytes: Vec<u8>, drops: Arc<AtomicUsize> }
        impl AsRef<[u8]> for Chunk {
            fn as_ref(&self) -> &[u8] { &self.bytes }
        }
        impl Drop for Chunk {
            fn drop(&mut self) { self.drops.fetch_add(1, Ordering::SeqCst); }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        let chunk = Chunk { bytes: b"data: one\n\ndata: two\n\n".to_vec(), drops: drops.clone() };
        let mut events = Events::new(stream::iter([Ok(chunk)]));
        assert_eq!(events.next().await.unwrap().unwrap().data, "one");
        assert_eq!(drops.load(Ordering::SeqCst), 0, "the pending event uses the original chunk");
        assert_eq!(events.next().await.unwrap().unwrap().data, "two");
        assert!(events.next().await.unwrap().is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 1, "a drained chunk is released before waiting for more");
        let chunk = Chunk { bytes: b"data: first\n\ndata: pending\n\n".to_vec(), drops: drops.clone() };
        let mut events = Events::new(stream::iter([Ok(chunk)]));
        assert_eq!(events.next().await.unwrap().unwrap().data, "first");
        drop(events);
        assert_eq!(drops.load(Ordering::SeqCst), 2, "dropping a reader releases its unconsumed chunk");
    }

    #[tokio::test]
    #[ignore = "manual server-sent event parsing measurement"]
    async fn measure_event_parsing_without_transport() {
        let chunk = "data: a fixed streamed reply\n\n".repeat(64);
        let mut samples = Vec::new();
        for _ in 0..31 {
            let chunks = stream::iter((0..128).map(|_| Ok(chunk.as_bytes())));
            let mut events = Events::new(chunks);
            let start = std::time::Instant::now();
            let mut count = 0;
            while let Some(event) = events.next().await.unwrap() {
                assert!(event.event.is_empty());
                assert_eq!(event.data, "a fixed streamed reply");
                count += 1;
            }
            samples.push(start.elapsed());
            assert_eq!(count, 8192);
        }
        samples.sort();
        println!("8192 events in 128 chunks median={:?} p95={:?}", samples[15], samples[28]);
    }

    #[tokio::test]
    async fn incomplete_events_are_not_committed_and_errors_survive() {
        for input in [
            "data: partial",
            "data: partial\n",
            "event: error\n\n",
            "\u{feff}",
        ] {
            let mut events = Events::new(stream::iter([Ok(input.as_bytes())]));
            assert!(events.next().await.unwrap().is_none());
        }
        for data in [&b"data: private\xff\n\n"[..], &b"private\xfe"[..]] {
            let mut events = Events::new(stream::iter([Ok(data)]));
            let error = events.next().await.err().unwrap().to_string();
            assert!(error.contains("invalid event framing"));
            assert!(!error.contains("private"));
        }
        let mut events = Events::new(stream::iter([
            Ok("data: ok\n\n"),
            Err(anyhow!("test transport")),
        ]));
        assert_eq!(events.next().await.unwrap().unwrap().data, "ok");
        assert_eq!(
            events.next().await.err().unwrap().to_string(),
            "test transport"
        );
    }
}
