//! Voice discovery can start on demand before the main window draws.
//! An unsuccessful scan tells us nothing about which voices are installed.
use crate::i18n::tr;
use iced::{Subscription, window};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Discovery {
    Waiting,
    Loading,
    Complete,
    Failed(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    TimedOut,
    Unavailable,
}

impl Failure {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::TimedOut => tr("Voice discovery timed out. Try again in Voice settings."),
            Self::Unavailable => tr("The installed system speech service is unavailable"),
        }
    }
}

pub(crate) type Scan<T> = Result<Vec<T>, Failure>;

pub(super) fn first_redraw(already_seen: bool) -> Subscription<window::Id> {
    if already_seen {
        return Subscription::none();
    }
    iced::event::listen_raw(|event, _, id| {
        matches!(
            event,
            iced::Event::Window(window::Event::RedrawRequested(_))
        )
        .then_some(id)
    })
}

pub(super) async fn bounded<T>(scan: impl Future<Output = Scan<T>>, limit: Duration) -> Scan<T> {
    tokio::time::timeout(limit, scan)
        .await
        .map_err(|_| Failure::TimedOut)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_failure_and_a_successful_empty_scan_are_distinct() {
        let slow = std::future::pending::<Scan<()>>();
        assert_eq!(
            bounded(slow, Duration::from_millis(1)).await,
            Err(Failure::TimedOut)
        );
        let failed = async { Err(Failure::Unavailable) };
        assert_eq!(
            bounded::<()>(failed, Duration::from_secs(1)).await,
            Err(Failure::Unavailable)
        );
        assert_eq!(
            bounded::<()>(async { Ok(vec![]) }, Duration::from_secs(1)).await,
            Ok(vec![])
        );
    }
}
