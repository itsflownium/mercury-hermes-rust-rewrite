//! Installed speech services are optional. A slow service must not delay the
//! main window or make an early playback request jump to another conversation.
use iced::{Subscription, window};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Discovery {
    Waiting,
    Loading,
    Complete,
}

impl Discovery {
    pub(super) fn first_redraw(self) -> Subscription<window::Id> {
        if self != Discovery::Waiting {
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
}

pub(super) async fn bounded<T>(scan: impl Future<Output = Vec<T>>, limit: Duration) -> Vec<T> {
    tokio::time::timeout(limit, scan).await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unresponsive_service_does_not_hold_up_speech_forever() {
        let slow = std::future::pending::<Vec<u8>>();
        assert!(bounded(slow, Duration::from_millis(1)).await.is_empty());
        assert_eq!(
            bounded(async { vec![1] }, Duration::from_secs(1)).await,
            vec![1]
        );
    }
}
