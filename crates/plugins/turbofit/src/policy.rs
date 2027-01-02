//! When to shrink, release, restore or grow the loaded model. Pure decisions, no side effects.
//!
//! Levels are ordered best first, so a higher index needs less memory.

/// GPU memory left for another program on a card it is using.
const CONTENTION_RESERVE_MB: u64 = 8192;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Level {
    /// Needed on each card, in card order.
    pub vram_mb: Vec<u64>,
    pub ram_mb: u64,
}

/// Times are in seconds on one monotonic clock.
#[derive(Debug, Clone, PartialEq)]
pub struct Timing {
    pub shrink_after: f64,
    pub grow_after: f64,
    pub cooldown: f64,
    pub grow_margin_mb: u64,
    pub failure_limit: usize,
    pub failure_window: f64,
}

impl Default for Timing {
    /// The values TurboFit ships in its runtime profiles.
    fn default() -> Self {
        Self {
            shrink_after: 5.0,
            grow_after: 120.0,
            cooldown: 30.0,
            grow_margin_mb: 512,
            failure_limit: 3,
            failure_window: 300.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct State {
    pub current: usize,
    pub last_stable: usize,
    pub pending: Option<usize>,
    /// The best level recommended for this hardware. Growth stops here.
    pub ceiling: usize,
    /// The model is unloaded because another program needs the GPU.
    pub released: bool,
    pub short_since: Option<f64>,
    pub spare_since: Option<f64>,
    pub cooldown_until: f64,
    pub failures: Vec<f64>,
    pub no_growth_until: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Per card, counting memory our model already holds as available.
    pub available_mb: Vec<u64>,
    pub contended: Vec<bool>,
    pub ram_mb: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Wait,
    Load(usize),
    Release,
}

/// One control tick while no load is in progress.
pub fn tick(
    state: &mut State,
    now: &Snapshot,
    levels: &[Level],
    timing: &Timing,
    time: f64,
) -> Action {
    let Some(current) = levels.get(state.current) else {
        return Action::Wait;
    };
    if state.pending.is_some() {
        return Action::Wait;
    }
    let contended = on_contended_card(current, now);
    let short = contended || !fits(current, &now.available_mb, now.ram_mb, 0);
    if state.released {
        return restore(state, short, timing, time);
    }
    if time < state.cooldown_until {
        return Action::Wait;
    }
    if short {
        shrink(state, now, levels, contended, timing, time)
    } else {
        grow(state, now, levels, timing, time)
    }
}

/// Record a finished load. Returns the level to go back to when it failed.
pub fn finish(state: &mut State, loaded: bool, timing: &Timing, time: f64) -> Option<usize> {
    let target = state.pending.take()?;
    (state.short_since, state.spare_since) = (None, None);
    state.cooldown_until = time + timing.cooldown;
    if loaded {
        (state.current, state.last_stable) = (target, target);
        return None;
    }
    state
        .failures
        .retain(|at| *at >= time - timing.failure_window);
    state.failures.push(time);
    if state.failures.len() >= timing.failure_limit {
        state.no_growth_until = state.no_growth_until.max(time + timing.failure_window);
    }
    state.current = state.last_stable;
    Some(state.last_stable)
}

/// One quiet reading does not mean the other program has finished, so wait before reloading.
fn restore(state: &mut State, short: bool, timing: &Timing, time: f64) -> Action {
    if short {
        state.spare_since = None;
        return Action::Wait;
    }
    if !waited(&mut state.spare_since, timing.grow_after, time) {
        return Action::Wait;
    }
    state.released = false;
    load(state, state.current)
}

fn shrink(
    state: &mut State,
    now: &Snapshot,
    levels: &[Level],
    contended: bool,
    timing: &Timing,
    time: f64,
) -> Action {
    state.spare_since = None;
    if !waited(&mut state.short_since, timing.shrink_after, time) {
        return Action::Wait;
    }
    let budget = if contended {
        shared_budget(now)
    } else {
        now.available_mb.clone()
    };
    let smaller =
        (state.current + 1..levels.len()).find(|at| fits(&levels[*at], &budget, now.ram_mb, 0));
    match smaller {
        Some(target) => load(state, target),
        // Nothing smaller fits beside the other program, so give the GPU up.
        None if contended => {
            state.released = true;
            state.short_since = None;
            Action::Release
        }
        None => Action::Wait,
    }
}

fn grow(state: &mut State, now: &Snapshot, levels: &[Level], timing: &Timing, time: f64) -> Action {
    state.short_since = None;
    let blocked = state.current <= state.ceiling || time < state.no_growth_until;
    let target = state.current.saturating_sub(1);
    if blocked
        || !fits(
            &levels[target],
            &now.available_mb,
            now.ram_mb,
            timing.grow_margin_mb,
        )
    {
        state.spare_since = None;
        return Action::Wait;
    }
    if waited(&mut state.spare_since, timing.grow_after, time) {
        load(state, target)
    } else {
        Action::Wait
    }
}

/// The best level that fits right now, or the smallest when none does.
pub fn first(now: &Snapshot, levels: &[Level]) -> usize {
    let usable = |level: &Level| fits(level, &now.available_mb, now.ram_mb, 0);
    levels
        .iter()
        .position(usable)
        .unwrap_or(levels.len().saturating_sub(1))
}

fn load(state: &mut State, target: usize) -> Action {
    state.last_stable = state.current;
    state.pending = Some(target);
    (state.short_since, state.spare_since) = (None, None);
    Action::Load(target)
}

fn waited(since: &mut Option<f64>, needed: f64, time: f64) -> bool {
    time - *since.get_or_insert(time) >= needed
}

fn fits(level: &Level, available: &[u64], ram_mb: u64, margin_mb: u64) -> bool {
    let cards = level.vram_mb.is_empty()
        || (level.vram_mb.len() == available.len()
            && level
                .vram_mb
                .iter()
                .zip(available)
                .all(|(need, have)| need + margin_mb <= *have));
    cards && level.ram_mb <= ram_mb
}

fn on_contended_card(level: &Level, now: &Snapshot) -> bool {
    level
        .vram_mb
        .iter()
        .zip(&now.contended)
        .any(|(need, contended)| *need > 0 && *contended)
}

fn shared_budget(now: &Snapshot) -> Vec<u64> {
    let reserve = |contended: Option<&bool>| {
        if contended == Some(&true) {
            CONTENTION_RESERVE_MB
        } else {
            0
        }
    };
    now.available_mb
        .iter()
        .enumerate()
        .map(|(at, mb)| mb.saturating_sub(reserve(now.contended.get(at))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMING: Timing = Timing {
        shrink_after: 5.0,
        grow_after: 60.0,
        cooldown: 30.0,
        grow_margin_mb: 1024,
        failure_limit: 2,
        failure_window: 300.0,
    };
    fn levels() -> Vec<Level> {
        [22000, 16000, 12000]
            .map(|mb| Level {
                vram_mb: vec![mb],
                ram_mb: 0,
            })
            .to_vec()
    }
    fn free(mb: u64) -> Snapshot {
        Snapshot {
            available_mb: vec![mb],
            contended: vec![false],
            ram_mb: 0,
        }
    }
    fn game(mb: u64) -> Snapshot {
        Snapshot {
            contended: vec![true],
            ..free(mb)
        }
    }
    fn at(current: usize) -> State {
        State {
            current,
            last_stable: current,
            ..State::default()
        }
    }

    #[test]
    fn a_brief_dip_changes_nothing() {
        let mut state = at(0);
        assert_eq!(
            tick(&mut state, &free(17000), &levels(), &TIMING, 0.0),
            Action::Wait
        );
        assert_eq!(
            tick(&mut state, &free(23000), &levels(), &TIMING, 4.0),
            Action::Wait
        );
        assert_eq!(
            tick(&mut state, &free(17000), &levels(), &TIMING, 6.0),
            Action::Wait
        );
        assert_eq!(
            tick(&mut state, &free(17000), &levels(), &TIMING, 11.0),
            Action::Load(1)
        );
        assert_eq!(
            tick(&mut state, &free(1000), &levels(), &TIMING, 99.0),
            Action::Wait,
            "a load is in progress"
        );
    }

    #[test]
    fn a_game_gets_the_card_and_the_model_returns_after_it_stays_closed() {
        let mut state = at(0);
        tick(&mut state, &game(18000), &levels(), &TIMING, 0.0);
        assert_eq!(
            tick(&mut state, &game(18000), &levels(), &TIMING, 5.0),
            Action::Release
        );
        assert_eq!(
            tick(&mut state, &game(23000), &levels(), &TIMING, 50.0),
            Action::Wait
        );
        assert_eq!(
            tick(&mut state, &free(23000), &levels(), &TIMING, 60.0),
            Action::Wait
        );
        assert_eq!(
            tick(&mut state, &game(23000), &levels(), &TIMING, 70.0),
            Action::Wait
        );
        assert_eq!(
            tick(&mut state, &free(23000), &levels(), &TIMING, 80.0),
            Action::Wait
        );
        assert_eq!(
            tick(&mut state, &free(23000), &levels(), &TIMING, 139.0),
            Action::Wait
        );
        assert_eq!(
            tick(&mut state, &free(23000), &levels(), &TIMING, 140.0),
            Action::Load(0)
        );
        assert!(!state.released);
    }

    #[test]
    fn a_smaller_level_is_used_when_it_fits_beside_the_other_program() {
        let mut state = at(0);
        tick(&mut state, &game(20192), &levels(), &TIMING, 0.0);
        assert_eq!(
            tick(&mut state, &game(20192), &levels(), &TIMING, 5.0),
            Action::Load(2)
        );
    }

    #[test]
    fn growth_is_one_level_at_a_time_with_margin_and_a_ceiling() {
        let mut state = State {
            ceiling: 1,
            ..at(2)
        };
        tick(&mut state, &free(17023), &levels(), &TIMING, 0.0);
        assert_eq!(
            tick(&mut state, &free(17023), &levels(), &TIMING, 60.0),
            Action::Wait,
            "margin missing"
        );
        tick(&mut state, &free(24000), &levels(), &TIMING, 61.0);
        assert_eq!(
            tick(&mut state, &free(24000), &levels(), &TIMING, 121.0),
            Action::Load(1)
        );
        assert_eq!(finish(&mut state, true, &TIMING, 125.0), None);
        tick(&mut state, &free(24000), &levels(), &TIMING, 200.0);
        assert_eq!(
            tick(&mut state, &free(24000), &levels(), &TIMING, 900.0),
            Action::Wait,
            "at the ceiling"
        );
    }

    #[test]
    fn failed_loads_roll_back_cool_down_and_pause_growth() {
        let mut state = State {
            pending: Some(1),
            ..at(2)
        };
        assert_eq!(finish(&mut state, false, &TIMING, 10.0), Some(2));
        assert_eq!(
            (state.current, state.cooldown_until, state.no_growth_until),
            (2, 40.0, 0.0)
        );
        assert_eq!(
            tick(&mut state, &free(1000), &levels(), &TIMING, 39.0),
            Action::Wait
        );
        state.pending = Some(1);
        assert_eq!(finish(&mut state, false, &TIMING, 50.0), Some(2));
        assert_eq!(state.no_growth_until, 350.0);
        assert_eq!(
            finish(&mut state, true, &TIMING, 60.0),
            None,
            "nothing was pending"
        );
    }

    #[test]
    fn system_memory_counts_too() {
        let level = Level {
            vram_mb: vec![1000],
            ram_mb: 500,
        };
        assert!(fits(&level, &[1000], 500, 0));
        assert!(!fits(&level, &[1000], 499, 0));
        assert!(!fits(&level, &[1000, 1000], 500, 0), "card count changed");
    }
}
