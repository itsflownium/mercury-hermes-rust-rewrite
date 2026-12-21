//! One idle deadline per loaded recognizer. Preview and dictation runtimes
//! are short-lived, so a Tokio timer attached to either can disappear too soon.
use std::{
    sync::{Arc, Mutex, Weak, mpsc},
    time::{Duration, Instant},
};

pub(super) struct Cache<T> {
    state: Mutex<State<T>>,
    idle: Duration,
}

struct State<T> {
    value: Option<T>,
    last_use: Instant,
    // Dropping the owner disconnects the receiver immediately. The waiting
    // thread holds only a weak reference, never the model or its recordings.
    expiry: Option<mpsc::Sender<()>>,
    holds: usize,
}

impl<T: Send + 'static> Cache<T> {
    pub fn new(idle: Duration) -> Self {
        Self {
            state: Mutex::new(State {
                value: None,
                last_use: Instant::now(),
                expiry: None,
                holds: 0,
            }),
            idle,
        }
    }

    pub fn with<R>(self: &Arc<Self>, use_model: impl FnOnce(&mut Option<T>) -> R) -> Option<R> {
        let mut state = self.state.lock().ok()?;
        let result = use_model(&mut state.value);
        state.last_use = Instant::now();
        if state.value.is_some() && state.expiry.is_none() {
            let (tx, rx) = mpsc::channel();
            let owner = Arc::downgrade(self);
            let idle = self.idle;
            if std::thread::Builder::new()
                .name("speech-idle".into())
                .spawn(move || Self::expire(owner, rx, idle))
                .is_ok()
            {
                state.expiry = Some(tx);
            }
        }
        Some(result)
    }

    fn expire(owner: Weak<Self>, rx: mpsc::Receiver<()>, mut wait: Duration) {
        while let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(wait) {
            let Some(cache) = owner.upgrade() else { return };
            let Ok(mut state) = cache.state.lock() else {
                return;
            };
            if state.holds > 0 {
                wait = cache.idle;
                continue;
            }
            wait = cache.idle.saturating_sub(state.last_use.elapsed());
            if wait.is_zero() {
                let retired = state.value.take();
                state.expiry = None;
                drop(state);
                drop(retired);
                return;
            }
        }
    }

    pub fn keep_warm(self: &Arc<Self>) -> impl Drop + use<T> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.holds += 1;
        Hold(self.clone())
    }
}

struct Hold<T>(Arc<Cache<T>>);

impl<T> Drop for Hold<T> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.holds -= 1;
        state.last_use = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Model(mpsc::Sender<()>);
    impl Drop for Model {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn idle_models_retire_and_wake_word_holds_survive_the_deadline() {
        let idle = Duration::from_millis(40);
        let cache = Arc::new(Cache::new(idle));
        let hold = cache.keep_warm();
        let (tx, rx) = mpsc::channel();
        cache.with(|model| *model = Some(Model(tx))).unwrap();
        assert_eq!(
            rx.recv_timeout(idle * 3),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        drop(hold);
        rx.recv_timeout(Duration::from_secs(4)).unwrap();

        // A second take installs a new model and a new idle deadline.
        let (tx, rx) = mpsc::channel();
        cache
            .with(|value| {
                assert!(value.is_none());
                *value = Some(Model(tx));
            })
            .unwrap();
        rx.recv_timeout(Duration::from_secs(4)).unwrap();
    }

    #[test]
    fn dropping_the_service_does_not_keep_the_model_alive() {
        let (tx, rx) = mpsc::channel();
        let cache = Arc::new(Cache::new(Duration::from_secs(600)));
        cache.with(|model| *model = Some(Model(tx))).unwrap();
        drop(cache);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
}
