//! Bounded process-local telemetry. No dynamic attributes, bodies or error strings.
use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};
mod trace;
pub use trace::{Phase, Span, Trace};

static ACTIVE: AtomicU64 = AtomicU64::new(0);
static QUEUE: AtomicU64 = AtomicU64::new(0);
static CACHED: AtomicU64 = AtomicU64::new(0);
static UNCACHED: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static FIRST: Histogram = Histogram::new();
const TOOLS: [&str; 9] = [
    "terminal",
    "process_manage",
    "read_file",
    "patch",
    "write_file",
    "search_files",
    "list_directory",
    "get_current_time",
    "other",
];
static CALLS: [Counter; TOOLS.len()] = [const { Counter::new() }; TOOLS.len()];
const BOUNDS: [u64; 8] = [50, 100, 250, 500, 1000, 2500, 5000, 15000];

pub struct Gauge(&'static AtomicU64);
impl Drop for Gauge {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}
fn track(counter: &'static AtomicU64) -> Gauge {
    counter.fetch_add(1, Relaxed);
    Gauge(counter)
}
pub fn active() -> Gauge {
    track(&ACTIVE)
}
pub fn admission() -> Gauge {
    track(&QUEUE)
}
pub fn busy_retry() {
    BUSY.fetch_add(1, Relaxed);
}
pub fn tokens(hit: u64, miss: u64) {
    CACHED.fetch_add(hit, Relaxed);
    UNCACHED.fetch_add(miss, Relaxed);
}

struct Histogram {
    buckets: [AtomicU64; BOUNDS.len()],
    count: AtomicU64,
    sum: AtomicU64,
}
impl Histogram {
    const fn new() -> Self {
        Self {
            buckets: [const { AtomicU64::new(0) }; BOUNDS.len()],
            count: AtomicU64::new(0),
            sum: AtomicU64::new(0),
        }
    }
    fn record(&self, ms: u64) {
        self.sum.fetch_add(ms, Relaxed);
        self.count.fetch_add(1, Relaxed);
        for (max, bucket) in BOUNDS.iter().zip(&self.buckets) {
            if ms <= *max {
                bucket.fetch_add(1, Relaxed);
            }
        }
    }
    fn render(&self, s: &mut String) {
        s.push_str("# TYPE mercury_provider_first_text_seconds histogram\n");
        for (max, bucket) in BOUNDS.iter().zip(&self.buckets) {
            let _ = writeln!(
                s,
                "mercury_provider_first_text_seconds_bucket{{le=\"{}\"}} {}",
                *max as f64 / 1000.,
                bucket.load(Relaxed)
            );
        }
        let n = self.count.load(Relaxed);
        let _ = writeln!(
            s,
            "mercury_provider_first_text_seconds_bucket{{le=\"+Inf\"}} {n}\nmercury_provider_first_text_seconds_count {n}\nmercury_provider_first_text_seconds_sum {}",
            self.sum.load(Relaxed) as f64 / 1000.
        );
    }
}
struct Counter {
    count: AtomicU64,
    errors: AtomicU64,
    ms: AtomicU64,
}
impl Counter {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            ms: AtomicU64::new(0),
        }
    }
}

pub struct Call {
    start: Instant,
    tool: Option<usize>,
    first: bool,
    ok: bool,
    span: Span,
}
impl Call {
    pub fn provider() -> Self {
        ATTEMPTS.fetch_add(1, Relaxed);
        Self {
            start: Instant::now(),
            tool: None,
            first: false,
            ok: false,
            span: Span::new(Phase::Provider),
        }
    }
    pub fn tool(name: &str) -> Self {
        let i = TOOLS
            .iter()
            .position(|v| *v == name)
            .unwrap_or(TOOLS.len() - 1);
        Self {
            start: Instant::now(),
            tool: Some(i),
            first: false,
            ok: false,
            span: Span::new(Phase::Tool),
        }
    }
    pub fn text(&mut self, part: &str) {
        if !self.first && !part.is_empty() {
            self.first = true;
            FIRST.record(self.start.elapsed().as_millis() as u64);
        }
    }
    pub fn finish(&mut self, ok: bool) {
        self.ok = ok;
        self.span.outcome(ok);
    }
}
impl Drop for Call {
    fn drop(&mut self) {
        if let Some(index) = self.tool {
            let c = &CALLS[index];
            c.count.fetch_add(1, Relaxed);
            c.ms.fetch_add(self.start.elapsed().as_millis() as u64, Relaxed);
            if !self.ok {
                c.errors.fetch_add(1, Relaxed);
            }
        } else if !self.ok {
            FAILED.fetch_add(1, Relaxed);
        }
    }
}

pub fn render() -> String {
    let mut s = String::new();
    for (name, kind, value) in [
        ("active_runs", "gauge", &ACTIVE),
        ("admission_queue_depth", "gauge", &QUEUE),
        ("provider_attempts_total", "counter", &ATTEMPTS),
        ("provider_failures_total", "counter", &FAILED),
        ("sqlite_busy_retries_total", "counter", &BUSY),
        ("prompt_cache_hit_tokens_total", "counter", &CACHED),
        ("prompt_cache_miss_tokens_total", "counter", &UNCACHED),
    ] {
        let _ = writeln!(
            s,
            "# TYPE mercury_{name} {kind}\nmercury_{name} {}",
            value.load(Relaxed)
        );
    }
    FIRST.render(&mut s);
    for (name, c) in TOOLS.iter().zip(&CALLS) {
        for (key, value) in [
            ("calls_total", &c.count),
            ("errors_total", &c.errors),
            ("milliseconds_total", &c.ms),
        ] {
            let _ = writeln!(
                s,
                "mercury_tool_{key}{{tool=\"{name}\"}} {}",
                value.load(Relaxed)
            );
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(rss) = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))
            .and_then(|line| line.split_whitespace().next()?.parse::<u64>().ok())
    {
        let _ = writeln!(
            s,
            "process_resident_memory_bytes {}",
            rss.saturating_mul(1024)
        );
    }
    #[cfg(unix)]
    if let Ok(entries) = std::fs::read_dir(if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    }) {
        let _ = writeln!(s, "process_open_fds {}", entries.count().saturating_sub(1));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn labels_are_bounded_and_cancellation_releases_gauges() {
        let running = active();
        let waiting = admission();
        let mut request = Call::provider();
        request.text("");
        request.text("prompt synthetic-secret");
        request.text("another part");
        drop(request);
        drop(Call::tool("/private/synthetic-secret"));
        let text = render();
        assert!(!text.contains("synthetic-secret"));
        assert!(text.contains("mercury_tool_errors_total{tool=\"other\"} 1"));
        assert!(text.contains("mercury_provider_first_text_seconds_count 1"));
        assert!(text.contains("mercury_active_runs 1"));
        drop((running, waiting));
        assert!(render().contains("mercury_admission_queue_depth 0"));
    }
}
