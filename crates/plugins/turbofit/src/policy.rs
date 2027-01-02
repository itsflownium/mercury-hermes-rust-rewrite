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

pub mod pressure {
    //! Measure who is using each GPU. Other programs are only ever read, never signalled.
    use anyhow::{Context, Result, bail, ensure};
    use std::collections::BTreeSet;

    pub const CARD_QUERY: &[&str] = &[
        "nvidia-smi",
        "--query-gpu=index,uuid,memory.total,memory.used",
        "--format=csv,noheader,nounits",
    ];
    pub const PROCESS_QUERY: &[&str] = &[
        "nvidia-smi",
        "--query-compute-apps=gpu_uuid,pid,used_gpu_memory,process_name",
        "--format=csv,noheader,nounits",
    ];
    pub const ROCM_QUERY: &[&str] = &["rocm-smi", "--showmeminfo", "vram", "--json"];
    pub const XPU_CARD_QUERY: &[&str] = &[
        "xpu-smi",
        "--query-gpu=index,uuid,memory.total,memory.used",
        "--format=csv,noheader,nounits",
    ];
    pub const XPU_PROCESS_QUERY: &[&str] = &["xpu-smi", "ps"];
    /// The busiest adapter's memory in bytes. Counter class names are the same in every language.
    pub const WINDOWS_QUERY: &[&str] = &[
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUAdapterMemory | Measure-Object DedicatedUsage -Maximum).Maximum",
    ];
    /// Without a process list, other programs using more than the share left for them count as real work.
    const OTHERS_MB: u64 = 1536;
    const DESKTOP_MB: u64 = 256;
    const SAFETY_MB: u64 = 512;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Card {
        pub index: u32,
        pub uuid: String,
        pub total_mb: u64,
        pub used_mb: u64,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Process {
        pub gpu_uuid: String,
        pub pid: u32,
        pub used_mb: u64,
        pub desktop: bool,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CardPressure {
        /// Memory our model could use, including what it already holds.
        pub available_mb: u64,
        /// Another program is doing real GPU work on this card.
        pub contended: bool,
    }

    /// `ours` are processes Mercury started. `processes` is `None` when the driver cannot list them.
    pub fn measure(
        cards: &[Card],
        processes: Option<&[Process]>,
        ours: &BTreeSet<u32>,
        contention_mb: u64,
    ) -> Vec<CardPressure> {
        cards
            .iter()
            .map(|card| measure_card(card, processes.unwrap_or_default(), ours, contention_mb))
            .collect()
    }

    fn measure_card(
        card: &Card,
        processes: &[Process],
        ours: &BTreeSet<u32>,
        contention_mb: u64,
    ) -> CardPressure {
        let (mut managed, mut desktop, mut external, mut contended) = (0, 0, 0, false);
        for process in processes
            .iter()
            .filter(|process| process.gpu_uuid == card.uuid)
        {
            if ours.contains(&process.pid) {
                managed += process.used_mb;
            } else if process.desktop {
                desktop += process.used_mb;
            } else {
                external += process.used_mb;
                contended |= process.used_mb >= contention_mb;
            }
        }
        let desktop = desktop.max(DESKTOP_MB);
        // Memory nobody claims still is not ours to use.
        let unexplained = card.used_mb.saturating_sub(managed + desktop + external);
        let taken = desktop + external + unexplained + SAFETY_MB;
        CardPressure {
            available_mb: card.total_mb.saturating_sub(taken),
            contended,
        }
    }

    /// For drivers that cannot list processes. `held_mb` is what loading our model added.
    pub fn estimate(card: &Card, held_mb: u64) -> CardPressure {
        let others = card.used_mb.saturating_sub(held_mb);
        CardPressure {
            available_mb: card
                .total_mb
                .saturating_sub(others.max(DESKTOP_MB) + SAFETY_MB),
            contended: others > OTHERS_MB,
        }
    }

    pub fn parse_rocm(raw: &str) -> Result<Vec<Card>> {
        let report: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(raw).context("Invalid rocm-smi report")?;
        let mut cards = Vec::new();
        for (key, card) in &report {
            let Some(index) = key
                .strip_prefix("card")
                .and_then(|index| index.parse().ok())
            else {
                continue;
            };
            let field = |name: &str| -> Result<u64> {
                let value = card[name]
                    .as_str()
                    .with_context(|| format!("rocm-smi reported no {name}"))?;
                Ok(value
                    .trim()
                    .parse::<u64>()
                    .context("Invalid rocm-smi memory size")?
                    / (1024 * 1024))
            };
            let total_mb = field("VRAM Total Memory (B)")?;
            let used_mb = field("VRAM Total Used Memory (B)")?;
            cards.push(Card {
                index,
                uuid: String::new(),
                total_mb,
                used_mb,
            });
        }
        ensure!(!cards.is_empty(), "rocm-smi listed no GPUs");
        Ok(cards)
    }

    /// AMD cards as the Linux driver reports them, which needs no extra tool. `root` is `/sys/class/drm`.
    pub fn read_sysfs(root: &std::path::Path) -> Result<Vec<Card>> {
        let mut cards = Vec::new();
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(index) = name
                .strip_prefix("card")
                .and_then(|index| index.parse().ok())
            else {
                continue;
            };
            let field = |file: &str| -> Option<u64> {
                let raw = std::fs::read_to_string(entry.path().join("device").join(file)).ok()?;
                Some(raw.trim().parse::<u64>().ok()? / (1024 * 1024))
            };
            if let (Some(total_mb), Some(used_mb)) =
                (field("mem_info_vram_total"), field("mem_info_vram_used"))
            {
                cards.push(Card {
                    index,
                    uuid: String::new(),
                    total_mb,
                    used_mb,
                });
            }
        }
        Ok(cards)
    }

    /// The one card whose size matches, allowing for tools that round or reserve differently.
    pub fn by_size(cards: &[Card], memory_mb: u64) -> Option<Card> {
        let mut matching = cards
            .iter()
            .filter(|card| card.total_mb.abs_diff(memory_mb) * 20 <= memory_mb);
        let card = matching.next()?;
        matching.next().is_none().then(|| card.clone())
    }

    /// `xpu-smi ps` rows: PID, command, type, device, shared, memory in KiB, then four loads.
    /// The command may contain spaces, so the other columns are counted from the end.
    pub fn parse_xpu_processes(raw: &str, index: u32, uuid: &str) -> Vec<Process> {
        raw.lines()
            .filter_map(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                let tail = fields.len().checked_sub(8).filter(|tail| *tail >= 2)?;
                let pid = fields[0].parse().ok()?;
                let device: u32 = fields[tail + 1].parse().ok()?;
                let used_kib: u64 = fields[tail + 3].parse().ok()?;
                (device == index).then(|| Process {
                    gpu_uuid: uuid.into(),
                    pid,
                    used_mb: used_kib / 1024,
                    desktop: is_desktop(&fields[1..tail].join(" ")),
                })
            })
            .collect()
    }

    fn is_desktop(name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        [
            "xorg",
            "wayland",
            "gnome-shell",
            "kwin",
            "hyprland",
            "quickshell",
        ]
        .iter()
        .any(|part| name.contains(part))
    }

    pub fn parse_cards(raw: &str) -> Result<Vec<Card>> {
        let mut cards = Vec::new();
        for line in raw.lines().filter(|line| !line.trim().is_empty()) {
            let fields: Vec<_> = line.split(',').map(str::trim).collect();
            let [index, uuid, total, used] = fields[..] else {
                bail!("Unexpected nvidia-smi memory row")
            };
            cards.push(Card {
                index: index.parse().context("Invalid GPU index")?,
                uuid: uuid.into(),
                total_mb: total.parse().context("Invalid GPU memory size")?,
                used_mb: used.parse().context("Invalid GPU memory use")?,
            });
        }
        ensure!(!cards.is_empty(), "nvidia-smi listed no GPUs");
        Ok(cards)
    }

    pub fn parse_processes(raw: &str) -> Result<Vec<Process>> {
        raw.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let fields: Vec<_> = line.splitn(4, ',').map(str::trim).collect();
                let [uuid, pid, used, name] = fields[..] else {
                    bail!("Unexpected nvidia-smi process row")
                };
                Ok(Process {
                    gpu_uuid: uuid.into(),
                    pid: pid.parse().context("Invalid GPU process ID")?,
                    used_mb: used.parse().context("Invalid GPU process memory")?,
                    desktop: is_desktop(name),
                })
            })
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn pressure(used: u64, processes: &str) -> CardPressure {
            let cards = parse_cards(&format!("0, GPU-a, 24576, {used}")).unwrap();
            measure(
                &cards,
                Some(&parse_processes(processes).unwrap()),
                &BTreeSet::from([10]),
                1024,
            )[0]
        }

        #[test]
        fn our_own_model_does_not_count_as_pressure() {
            let own = pressure(20256, "GPU-a, 10, 20000, llama-server");
            assert_eq!(
                own,
                CardPressure {
                    available_mb: 24576 - 256 - 512,
                    contended: false
                }
            );
        }

        #[test]
        fn another_program_reduces_memory_and_marks_the_card() {
            let game = pressure(
                28256,
                "GPU-a, 10, 20000, llama-server\nGPU-a, 99, 8000, /games/a, b.exe",
            );
            assert_eq!(
                game,
                CardPressure {
                    available_mb: 24576 - 256 - 8000 - 512,
                    contended: true
                }
            );
            assert!(!pressure(800, "GPU-a, 99, 500, browser").contended);
            assert!(!pressure(3000, "GPU-a, 99, 3000, /usr/lib/Xorg").contended);
            assert!(!pressure(300, "GPU-other, 99, 9000, game").contended);
        }

        #[test]
        fn unexplained_memory_is_not_offered() {
            let cards = parse_cards("0, GPU-a, 24576, 4256").unwrap();
            let unknown = measure(&cards, None, &BTreeSet::new(), 1024)[0];
            assert_eq!(
                unknown,
                CardPressure {
                    available_mb: 24576 - 4256 - 512,
                    contended: false
                }
            );
        }

        #[test]
        fn a_game_is_noticed_without_a_process_list() {
            let card = |used_mb| Card {
                index: 0,
                uuid: String::new(),
                total_mb: 16384,
                used_mb,
            };
            let idle = estimate(&card(12600), 12000);
            assert_eq!(
                idle,
                CardPressure {
                    available_mb: 16384 - 600 - 512,
                    contended: false
                }
            );
            let game = estimate(&card(15900), 12000);
            assert!(game.contended && game.available_mb < 12000);
            assert!(!estimate(&card(100), 0).contended);
        }

        #[test]
        fn amd_cards_are_read_from_either_source() {
            let raw = r#"{"card0": {"VRAM Total Memory (B)": "17163091968", "VRAM Total Used Memory (B)": "1073741824"}, "system": {}}"#;
            let cards = parse_rocm(raw).unwrap();
            assert_eq!((cards[0].total_mb, cards[0].used_mb), (16368, 1024));
            assert!(parse_rocm("{}").is_err() && parse_rocm(r#"{"card0": {}}"#).is_err());
            let root = tempfile::tempdir().unwrap();
            for (name, total) in [("card1", "17163091968"), ("card2", "536870912")] {
                let device = root.path().join(name).join("device");
                std::fs::create_dir_all(&device).unwrap();
                std::fs::write(device.join("mem_info_vram_total"), format!("{total}\n")).unwrap();
                std::fs::write(device.join("mem_info_vram_used"), "268435456\n").unwrap();
            }
            std::fs::create_dir_all(root.path().join("card1-DP-1")).unwrap();
            let cards = read_sysfs(root.path()).unwrap();
            assert_eq!(cards.len(), 2);
            assert_eq!(by_size(&cards, 16384).unwrap().used_mb, 256);
            assert!(by_size(&cards, 8192).is_none());
            let twins = [cards[0].clone(), cards[0].clone()];
            assert!(
                by_size(&twins, twins[0].total_mb).is_none(),
                "two equal cards are ambiguous"
            );
        }

        #[test]
        fn intel_processes_keep_commands_with_spaces() {
            let raw = "PID Command Type DeviceID SHR MEM Cmp% Rnd% Med% Cpy%\n42 /opt/my game/run G 1 0 4194304 1.0 2.0 0 0\n43 kwin_wayland G 1 0 204800 0 0 0 0\n44 other G 0 0 1024 0 0 0 0\n";
            let found = parse_xpu_processes(raw, 1, "u");
            assert_eq!(
                found
                    .iter()
                    .map(|p| (p.pid, p.used_mb, p.desktop))
                    .collect::<Vec<_>>(),
                [(42, 4096, false), (43, 200, true)]
            );
        }

        #[test]
        fn malformed_rows_are_errors() {
            assert!(parse_cards("").is_err());
            assert!(parse_cards("0, GPU-a, 24576").is_err());
            assert!(parse_processes("GPU-a, x, 1, name").is_err());
            assert!(parse_processes("").unwrap().is_empty());
        }
    }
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
