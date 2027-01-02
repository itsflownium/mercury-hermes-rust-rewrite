//! Keep the best model that fits loaded, and move between setups as memory comes and goes.
use crate::{
    policy::{self, Action, Level, Snapshot, State, Timing},
    server::{Active, Status},
};
use anyhow::{Context, Result};
use std::time::Duration;
use tokio::{sync::watch, time::Instant};

const TICK: Duration = Duration::from_secs(1);

/// What the loop needs from the computer. Tests use a stand-in.
pub trait Host {
    /// Load one setup and describe it. Nothing else is running when this is called.
    async fn start(&mut self, at: usize) -> Result<Status>;
    async fn stop(&mut self) -> Result<()>;
    fn running(&mut self) -> bool;
    /// Memory available to our model, or `None` when it cannot be measured right now.
    async fn sample(&mut self, loaded: Option<usize>) -> Option<Snapshot>;
}

pub struct Control<H> {
    pub host: H,
    pub levels: Vec<Level>,
    pub timing: Timing,
    pub status: watch::Sender<Status>,
    pub active: Active,
}

impl<H: Host> Control<H> {
    /// Load the best setup that starts, then adapt until the caller drops this future.
    pub async fn run(&mut self) -> Result<()> {
        let began = Instant::now();
        let (first, ceiling) = self.first().await?;
        let mut state = State {
            current: first,
            last_stable: first,
            ceiling,
            ..State::default()
        };
        loop {
            tokio::time::sleep(TICK).await;
            let time = began.elapsed().as_secs_f64();
            if !state.released && !self.host.running() {
                // It stopped on its own. Load the same setup again through the usual failure rules.
                state.last_stable = state.current;
                state.pending = Some(state.current);
                self.load(&mut state, began).await?;
                continue;
            }
            let loaded = (!state.released).then_some(state.current);
            let Some(now) = self.host.sample(loaded).await else {
                continue;
            };
            match policy::tick(&mut state, &now, &self.levels, &self.timing, time) {
                Action::Wait => {}
                Action::Release => {
                    self.status.send_replace(Status::Yielded);
                    self.host.stop().await?;
                }
                // Growing can wait for the chat to finish. Giving memory back cannot.
                Action::Load(target) if target < state.current && self.active.busy() => {
                    state.pending = None
                }
                Action::Load(_) => self.load(&mut state, began).await?,
            }
        }
    }

    /// Start with what fits now and return it with the best level worth growing to later. A level
    /// that fails to load is never tried again.
    async fn first(&mut self) -> Result<(usize, usize)> {
        let now = self.host.sample(None).await;
        let fits = now.map_or(0, |now| policy::first(&now, &self.levels));
        let mut problem = None;
        for at in fits..self.levels.len() {
            match self.host.start(at).await {
                Ok(ready) => {
                    self.status.send_replace(ready);
                    return Ok((at, if at == fits { 0 } else { at }));
                }
                Err(error) => problem = Some(error),
            }
        }
        Err(problem.context("No downloaded model fits this computer. Run setup first")?)
    }

    /// Load the pending setup, or go back to the last one that worked.
    async fn load(&mut self, state: &mut State, began: Instant) -> Result<()> {
        let Some(target) = state.pending else {
            return Ok(());
        };
        self.status.send_replace(Status::Loading);
        self.host.stop().await?;
        let started = self.host.start(target).await;
        let time = began.elapsed().as_secs_f64();
        let back = policy::finish(state, started.is_ok(), &self.timing, time);
        let started = match (started, back) {
            (Err(_), Some(back)) => self.host.start(back).await,
            (started, _) => started,
        };
        match started {
            Ok(ready) => {
                self.status.send_replace(ready);
            }
            Err(error) => {
                // Treated like a yield, so it is tried again once memory has been free for a while.
                state.released = true;
                self.status.send_replace(Status::Failed(format!(
                    "The local model could not be loaded: {error:#}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct Computer {
        free_mb: u64,
        game: bool,
        broken: Vec<usize>,
        loaded: Option<usize>,
        starts: Vec<usize>,
    }
    struct Fake(Rc<RefCell<Computer>>);

    impl Host for Fake {
        async fn start(&mut self, at: usize) -> Result<Status> {
            let mut computer = self.0.borrow_mut();
            assert!(
                computer.loaded.is_none(),
                "two models would be loaded at once"
            );
            computer.starts.push(at);
            if computer.broken.contains(&at) {
                bail!("broken");
            }
            computer.loaded = Some(at);
            Ok(ready(at))
        }
        async fn stop(&mut self) -> Result<()> {
            self.0.borrow_mut().loaded = None;
            Ok(())
        }
        fn running(&mut self) -> bool {
            self.0.borrow().loaded.is_some()
        }
        async fn sample(&mut self, _: Option<usize>) -> Option<Snapshot> {
            let computer = self.0.borrow();
            Some(Snapshot {
                available_mb: vec![computer.free_mb],
                contended: vec![computer.game],
                ram_mb: 0,
            })
        }
    }

    fn ready(at: usize) -> Status {
        Status::Ready {
            port: 1,
            model: format!("m{at}"),
            context: 65536,
        }
    }

    /// Run the loop for each step's seconds after applying its change, then check the status.
    async fn scenario(
        computer: Computer,
        steps: Vec<(fn(&mut Computer), u64, fn(&Status) -> bool)>,
    ) -> Vec<usize> {
        let computer = Rc::new(RefCell::new(computer));
        let (status, seen) = watch::channel(Status::Loading);
        let levels = [20000, 10000]
            .map(|mb| Level {
                vram_mb: vec![mb],
                ram_mb: 0,
            })
            .to_vec();
        let mut control = Control {
            host: Fake(computer.clone()),
            levels,
            timing: Timing::default(),
            status,
            active: Active::default(),
        };
        let run = control.run();
        tokio::pin!(run);
        for (number, (change, seconds, expected)) in steps.into_iter().enumerate() {
            change(&mut computer.borrow_mut());
            tokio::select! {
                ended = &mut run => panic!("the loop ended: {ended:?}"),
                _ = tokio::time::sleep(Duration::from_secs(seconds)) => {}
            }
            assert!(
                expected(&seen.borrow()),
                "step {number}: {:?}",
                *seen.borrow()
            );
        }
        computer.borrow().starts.clone()
    }

    #[tokio::test(start_paused = true)]
    async fn a_game_unloads_the_model_and_closing_it_brings_the_model_back() {
        let starts = scenario(
            Computer {
                free_mb: 23000,
                ..Computer::default()
            },
            vec![
                (|_| {}, 5, |status| *status == ready(0)),
                (
                    |pc| (pc.game, pc.free_mb) = (true, 15000),
                    10,
                    |status| *status == Status::Yielded,
                ),
                (
                    |pc| (pc.game, pc.free_mb) = (false, 23000),
                    60,
                    |status| *status == Status::Yielded,
                ),
                (|_| {}, 70, |status| *status == ready(0)),
            ],
        )
        .await;
        assert_eq!(starts, [0, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_computer_starts_small_and_grows_when_memory_is_free() {
        let computer = Computer {
            free_mb: 4000,
            ..Computer::default()
        };
        let starts = scenario(
            computer,
            vec![
                (|pc| pc.free_mb = 11000, 5, |status| *status == ready(1)),
                (|pc| pc.free_mb = 23000, 200, |status| *status == ready(0)),
            ],
        )
        .await;
        assert_eq!(starts, [1, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn less_memory_moves_to_a_smaller_setup_and_back() {
        let starts = scenario(
            Computer {
                free_mb: 23000,
                ..Computer::default()
            },
            vec![
                (|_| {}, 3, |status| *status == ready(0)),
                (|pc| pc.free_mb = 12000, 10, |status| *status == ready(1)),
                (|pc| pc.free_mb = 23000, 200, |status| *status == ready(0)),
            ],
        )
        .await;
        assert_eq!(starts, [0, 1, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_crashed_model_is_loaded_again_and_a_broken_one_is_reported_then_retried() {
        let starts = scenario(
            Computer {
                free_mb: 23000,
                ..Computer::default()
            },
            vec![
                (|_| {}, 3, |status| *status == ready(0)),
                (|pc| pc.loaded = None, 3, |status| *status == ready(0)),
                (
                    |pc| (pc.loaded, pc.broken) = (None, vec![0]),
                    3,
                    |status| matches!(status, Status::Failed(_)),
                ),
                (|pc| pc.broken.clear(), 130, |status| *status == ready(0)),
            ],
        )
        .await;
        assert_eq!(starts, [0, 0, 0, 0, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_setup_that_starts_is_used_and_becomes_the_limit() {
        let computer = Computer {
            free_mb: 23000,
            broken: vec![0],
            ..Computer::default()
        };
        assert_eq!(
            scenario(computer, vec![(|_| {}, 600, |status| *status == ready(1))]).await,
            [0, 1]
        );
    }
}
