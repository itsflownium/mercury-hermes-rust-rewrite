use std::{
    future::Future,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug)]
pub enum Phase {
    Http,
    WebSocket,
    Rpc,
    Admission,
    Authority,
    Turn,
    Compaction,
    Provider,
    Tool,
    Commit,
}
#[derive(Clone)]
pub struct Trace {
    trace: String,
    span: String,
    parent: Option<String>,
    flags: u8,
}
tokio::task_local! {static CURRENT:Trace;}

fn id() -> String {
    Uuid::new_v4().simple().to_string()
}
fn valid(input: &str, length: usize) -> bool {
    input.len() == length
        && input
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
impl Trace {
    pub fn incoming(header: Option<&str>) -> Self {
        let span = id()[..16].to_owned();
        if let Some(value) = header.filter(|v| v.len() == 55) {
            let mut parts = value.split('-');
            if let (Some("00"), Some(t), Some(p), Some(f), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) && valid(t, 32)
                && valid(p, 16)
                && valid(f, 2)
                && t.trim_matches('0') != ""
                && p.trim_matches('0') != ""
            {
                return Self {
                    trace: t.into(),
                    parent: Some(p.into()),
                    span,
                    flags: u8::from_str_radix(f, 16).unwrap_or(0) & 1,
                };
            }
        }
        Self {
            trace: id(),
            span,
            parent: None,
            flags: 1,
        }
    }
    pub fn capture() -> Self {
        CURRENT
            .try_with(Clone::clone)
            .unwrap_or_else(|_| Self::incoming(None))
    }
    pub async fn request<T>(&self, future: impl Future<Output = T>) -> T {
        let trace = Self::incoming(Some(&self.header()));
        let _span = trace.span(Phase::Rpc);
        trace.scope(future).await
    }
    pub fn child() -> Self {
        Self::incoming(CURRENT.try_with(Self::header).ok().as_deref())
    }
    pub fn header(&self) -> String {
        format!("00-{}-{}-{:02x}", self.trace, self.span, self.flags)
    }
    pub fn span(&self, phase: Phase) -> Span {
        let local =
            tracing::info_span!("mercury",phase=?phase,trace_id=%self.trace,span_id=%self.span);
        Span {
            trace: self.clone(),
            phase,
            start: Instant::now(),
            timestamp: now(),
            ok: None,
            local,
        }
    }
    pub async fn scope<T>(self, future: impl Future<Output = T>) -> T {
        CURRENT.scope(self, future).await
    }
}

fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

pub struct Span {
    trace: Trace,
    phase: Phase,
    start: Instant,
    timestamp: u128,
    ok: Option<bool>,
    local: tracing::Span,
}
impl Span {
    pub fn new(phase: Phase) -> Self {
        Trace::child().span(phase)
    }
    pub fn outcome(&mut self, success: bool) {
        self.ok = Some(success);
    }
    #[cfg(any(test, feature = "otel"))]
    fn wire(&self) -> serde_json::Value {
        use serde_json::json;
        let mut span = json!({"traceId":self.trace.trace,"spanId":self.trace.span,"name":format!("mercury.{:?}",self.phase),
            "kind":1,"startTimeUnixNano":self.timestamp.to_string(),
            "endTimeUnixNano":(self.timestamp+self.start.elapsed().as_nanos()).to_string(),
            "status":{"code":match self.ok{None=>0,Some(true)=>1,Some(false)=>2}}});
        if let Some(parent) = &self.trace.parent {
            span["parentSpanId"] = json!(parent);
        }
        json!({"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"mercury"}}]},
            "scopeSpans":[{"scope":{"name":"mercury"},"spans":[span]}]}]})
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        self.local.in_scope(|| {
            tracing::info!(phase=?self.phase,trace_id=%self.trace.trace,started_ns=%self.timestamp,
            elapsed_us=%self.start.elapsed().as_micros(),succeeded=?self.ok,"phase complete")
        });
        #[cfg(feature = "otel")]
        if self.trace.flags == 1 {
            export(self);
        }
    }
}

#[cfg(feature = "otel")]
fn export(span: &Span) {
    use reqwest::{Client, Url};
    use std::{sync::OnceLock, time::Duration};
    static ENDPOINT: OnceLock<Option<(Client, Url)>> = OnceLock::new();
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Some((client, url)) = ENDPOINT.get_or_init(|| {
        let mut base = Url::parse(&std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").ok()?).ok()?;
        let local = matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if !(base.scheme() == "https" || local && base.scheme() == "http")
            || base.password().is_some()
            || !base.username().is_empty()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return None;
        }
        base.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .push("v1")
            .push("traces");
        Some((
            Client::builder()
                .timeout(Duration::from_secs(2))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok()?,
            base,
        ))
    }) else {
        return;
    };
    let Ok(slot) = SLOTS.try_acquire() else {
        return;
    };
    let request = client.post(url.clone()).json(&span.wire());
    runtime.spawn(async move {
        let _slot = slot;
        let _ = request.send().await;
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn propagation_filters_input_and_retains_only_opaque_ids() {
        let parent = "00-1234567890abcdef1234567890abcdef-1234567890abcdef-00";
        let trace = Trace::incoming(Some(parent));
        assert_eq!(&trace.header()[..36], &parent[..36]);
        for value in [
            "prompt or synthetic-secret",
            &parent.replace("1234567890abcdef", "0000000000000000"),
            &parent.to_uppercase(),
        ] {
            assert!(Trace::incoming(Some(value)).parent.is_none());
        }
        let expected = trace.span.clone();
        trace
            .scope(async {
                let span = Span::new(Phase::Provider);
                assert_eq!(span.trace.parent.as_ref(), Some(&expected));
                assert!(!span.wire().to_string().contains("synthetic-secret"));
            })
            .await;
    }
}
