//! Content-free launch timings. Only the opt-in trace writes to stderr.
use iced::{Task, widget};
use std::{
    io::Write,
    sync::OnceLock,
    time::{Duration, Instant},
};

static START: OnceLock<Instant> = OnceLock::new();
static TRACE: OnceLock<bool> = OnceLock::new();
static PROVIDER: OnceLock<u64> = OnceLock::new();
static CATALOG: OnceLock<u64> = OnceLock::new();
static WINDOW: OnceLock<u64> = OnceLock::new();
static REDRAW: OnceLock<u64> = OnceLock::new();

pub(super) fn begin() {
    START.get_or_init(Instant::now);
    TRACE.get_or_init(|| {
        std::env::var_os("MERCURY_STARTUP_TRACE").as_deref() == Some(std::ffi::OsStr::new("1"))
    });
}

pub(super) fn milestones() -> serde_json::Value {
    serde_json::json!({
        "provider": PROVIDER.get(), "catalog": CATALOG.get(),
        "window_open": WINDOW.get(), "first_redraw": REDRAW.get(),
    })
}

fn line(stage: &'static str, elapsed: Duration) -> String {
    format!("mercury-startup {stage} {}", elapsed.as_micros())
}

pub(super) fn mark(stage: &'static str) {
    if let Some(start) = START.get() {
        let elapsed = start.elapsed();
        let milestone = match stage {
            "provider" => Some(&PROVIDER),
            "catalog" => Some(&CATALOG),
            "window_open" => Some(&WINDOW),
            "first_redraw" => Some(&REDRAW),
            _ => None,
        };
        if let Some(destination) = milestone {
            let _ = destination.set(elapsed.as_millis() as u64);
        }
        if TRACE.get() == Some(&true) {
            let _ = writeln!(std::io::stderr().lock(), "{}", line(stage, elapsed));
        }
    }
}

/// Run the observation after Iced has applied focus. Onboarding and other
/// screens can legitimately have no composer. Never manufacture an input.
pub(super) fn focus<T: Send + 'static>(id: &'static str) -> Task<T> {
    let focus = widget::operation::focus(id);
    if TRACE.get() != Some(&true) {
        return focus;
    }
    focus.chain(widget::operation::is_focused(id).then(|focused| {
        mark(if focused {
            "composer_focused"
        } else {
            "composer_unfocused"
        });
        Task::none()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timings_are_cumulative_microseconds() {
        assert_eq!(
            line("redraw", Duration::new(2, 1_234_999)),
            "mercury-startup redraw 2001234"
        );
    }
}
