//! Opt-in, content-free launch timings. Never log paths, chat text or provider details.
use iced::{Task, widget};
use std::{
    io::Write,
    sync::OnceLock,
    time::{Duration, Instant},
};

static START: OnceLock<Instant> = OnceLock::new();

pub(super) fn begin() {
    if std::env::var_os("MERCURY_STARTUP_TRACE").as_deref() == Some(std::ffi::OsStr::new("1")) {
        START.get_or_init(Instant::now);
    }
}

fn line(stage: &'static str, elapsed: Duration) -> String {
    format!("mercury-startup {stage} {}", elapsed.as_micros())
}

pub(super) fn mark(stage: &'static str) {
    if let Some(start) = START.get() {
        let _ = writeln!(std::io::stderr().lock(), "{}", line(stage, start.elapsed()));
    }
}

/// Run the observation after Iced has applied focus. Onboarding and other
/// screens can legitimately have no composer. Never manufacture an input.
pub(super) fn focus<T: Send + 'static>(id: &'static str) -> Task<T> {
    let focus = widget::operation::focus(id);
    if START.get().is_none() {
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
