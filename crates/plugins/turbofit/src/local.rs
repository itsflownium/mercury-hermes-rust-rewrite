//! Check, download and run a local model. The desktop app and the terminal commands share this.
use crate::{
    catalog::Model,
    choose::{self, Rung},
    control::{Control, Host},
    download,
    engine::{self, Engine, Launch},
    hardware::{self, Backend, Device, Hardware},
    install,
    policy::{Level, Snapshot, Timing},
    pressure::{self, Card, CardPressure},
    server::{self, Active, Status},
    system,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    env::consts::{ARCH, OS},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch};

/// TurboFit's own port, so existing clients keep working.
pub const ADDRESS: &str = "127.0.0.1:8091";
const LOAD_LIMIT: Duration = Duration::from_secs(900);
/// Another program using this much GPU memory is doing real work. The same limit as TurboFit.
const CONTENTION_MB: u64 = 512;
const GIB: u64 = 1024 * 1024 * 1024;

/// The recommended model for this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub id: &'static str,
    pub name: &'static str,
    pub context: u32,
    /// GPU and system memory used while it runs.
    pub memory_bytes: u64,
    pub download_bytes: u64,
    /// This model is downloaded.
    pub installed: bool,
}

/// Run one probe command with a time limit. Only called from a blocking task.
fn command(args: &[&str]) -> Result<String> {
    let (program, rest) = args.split_first().context("Empty command")?;
    let mut command = tokio::process::Command::new(program);
    command.args(rest).stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let limit = Duration::from_secs(if *program == "vulkaninfo" { 30 } else { 10 });
    let output = tokio::runtime::Handle::current()
        .block_on(async { tokio::time::timeout(limit, command.output()).await })
        .with_context(|| format!("{program} did not answer"))??;
    ensure!(output.status.success(), "{program} failed");
    Ok(String::from_utf8(output.stdout)?)
}

pub async fn hardware() -> Result<Hardware> {
    tokio::task::spawn_blocking(|| {
        let memory = system::memory(OS, command)?;
        hardware::probe(OS, ARCH, memory.total_mb, command)
    })
    .await?
}

/// Recommend a model without downloading anything.
pub async fn check(dir: PathBuf) -> Result<Offer> {
    offer(&hardware().await?, &dir)
}

pub(crate) fn offer(hardware: &Hardware, dir: &Path) -> Result<Offer> {
    let rung = best(hardware)?;
    Ok(Offer {
        id: rung.model.id,
        name: rung.model.name,
        context: rung.plan.context,
        memory_bytes: rung.plan.vram_bytes + rung.plan.ram_bytes,
        download_bytes: rung.model.footprint.total_bytes,
        installed: installed(dir, rung.model),
    })
}

fn best(hardware: &Hardware) -> Result<Rung> {
    choose::ladder(hardware)?
        .into_iter()
        .next()
        .context("No supported model fits this computer")
}

fn backend(hardware: &Hardware) -> Option<Backend> {
    hardware.devices.first().map(|device| device.backend)
}

fn models(dir: &Path) -> PathBuf {
    dir.join("models")
}

fn installed(dir: &Path, model: &Model) -> bool {
    model.assets().all(|asset| {
        std::fs::metadata(models(dir).join(asset.path))
            .is_ok_and(|file| file.is_file() && file.len() == asset.bytes)
    })
}

/// Download the recommended model and llama.cpp. `progress` gets the model bytes done so far.
/// Dropping the future pauses the download, and the next call continues it.
pub async fn fetch(dir: PathBuf, progress: impl Fn(u64) + Send + Sync) -> Result<Offer> {
    let hardware = hardware().await?;
    let rung = best(&hardware)?;
    std::fs::create_dir_all(&dir)?;
    let needed = rung
        .model
        .footprint
        .total_bytes
        .saturating_sub(downloaded(&dir, rung.model))
        + 2 * GIB;
    let free = fs2::available_space(&dir)?;
    ensure!(
        free >= needed,
        "This download needs {} GB of free space, and this disk has {} GB",
        needed.div_ceil(1_000_000_000),
        free / 1_000_000_000
    );
    let client = download::client()?;
    install::server(
        &client,
        &dir.join("llama.cpp"),
        OS,
        ARCH,
        backend(&hardware),
        |_| {},
    )
    .await?;
    let base = format!(
        "https://huggingface.co/{}/resolve/{}",
        rung.model.repository, rung.model.revision
    );
    let mut before = 0;
    for asset in rung.model.assets() {
        download::fetch(&client, &base, asset, &models(&dir), |bytes| {
            progress(before + bytes)
        })
        .await?;
        before += asset.bytes;
    }
    offer(&hardware, &dir)
}

/// Bytes already on disk, so a resumed download does not ask for its full size again.
fn downloaded(dir: &Path, model: &Model) -> u64 {
    let Ok(files) = std::fs::read_dir(models(dir)) else {
        return 0;
    };
    files
        .flatten()
        .filter(|file| {
            model
                .assets()
                .any(|asset| file.file_name().to_string_lossy().starts_with(asset.path))
        })
        .filter_map(|file| Some(file.metadata().ok()?.len()))
        .sum()
}

struct Computer {
    hardware: Hardware,
    /// The cards in use, largest first. Empty for shared memory or no GPU.
    cards: Vec<Device>,
    rungs: Vec<Rung>,
    dir: PathBuf,
    server: PathBuf,
    engine: Option<Engine>,
    /// Memory that loading the model added, for drivers that cannot list processes.
    added_mb: u64,
}

impl Computer {
    /// Memory in use on the first card, when its driver cannot say which program uses it.
    async fn used(&self) -> Option<u64> {
        let card = self
            .cards
            .first()
            .filter(|card| card.backend != Backend::Cuda)?
            .clone();
        tokio::task::spawn_blocking(move || Some(read_card(&card).ok()?.used_mb))
            .await
            .ok()?
    }
}

impl Host for Computer {
    async fn start(&mut self, at: usize) -> Result<Status> {
        let rung = self.rungs[at].clone();
        let file = |name: &str| models(&self.dir).join(name);
        let launch = Launch {
            server: self.server.clone(),
            model: file(rung.model.weights.path),
            projector: rung.model.projector.as_ref().map(|asset| file(asset.path)),
            alias: rung.model.id.into(),
            plan: rung.plan,
            gpu: !self.hardware.devices.is_empty(),
            main_gpu: self
                .cards
                .first()
                .map_or(0, |card| place_of(&self.hardware.devices, card)),
            cards: self.cards.clone(),
            split: rung.split,
        };
        let before = self.used().await;
        let engine = Engine::start(&launch, &self.dir.join("llama.cpp.log"), LOAD_LIMIT).await?;
        let port = engine.port;
        self.engine = Some(engine);
        self.added_mb = match (before, self.used().await) {
            (Some(before), Some(after)) => after.saturating_sub(before),
            _ => rung.plan.vram_bytes / (1024 * 1024),
        };
        Ok(Status::Ready {
            port,
            model: rung.model.id.into(),
            context: rung.plan.context,
        })
    }

    async fn stop(&mut self) -> Result<()> {
        self.added_mb = 0;
        match self.engine.take() {
            Some(mut engine) => engine.stop().await,
            None => Ok(()),
        }
    }

    fn running(&mut self) -> bool {
        self.engine.as_mut().is_some_and(Engine::running)
    }

    async fn sample(&mut self, loaded: Option<usize>) -> Option<Snapshot> {
        let held = loaded.map(|at| self.rungs[at].level(self.hardware.pool(), self.cards.len()));
        let ours = self.engine.iter().filter_map(Engine::pid).collect();
        let (usable, cards, added) = (
            self.hardware.usable_ram_mb(),
            self.cards.clone(),
            self.added_mb,
        );
        let read = move || sample(usable, &cards, held, added, &ours);
        tokio::task::spawn_blocking(read).await.ok()?.ok()
    }
}

/// llama.cpp numbers the separate cards from zero and skips integrated ones.
fn place_of(devices: &[Device], card: &Device) -> usize {
    devices
        .iter()
        .filter(|other| other.index < card.index)
        .count()
}

/// Memory our model holds counts as available, because it can be reused for the next setup.
fn sample(
    usable_mb: u64,
    cards: &[Device],
    held: Option<Level>,
    added_mb: u64,
    ours: &BTreeSet<u32>,
) -> Result<Snapshot> {
    let (held_gpu, held_ram) = held.map_or((0, 0), |level| {
        (level.vram_mb.iter().sum::<u64>(), level.ram_mb)
    });
    let free = system::memory(OS, command)?.free_mb;
    if cards.is_empty() {
        let available = (free + held_gpu).min(usable_mb);
        return Ok(Snapshot {
            available_mb: vec![available],
            contended: vec![false],
            ram_mb: 0,
        });
    }
    let now = if cards.iter().all(|card| card.backend == Backend::Cuda) {
        nvidia(cards, ours)?
    } else {
        cards
            .iter()
            .map(|card| other(card, added_mb, ours))
            .collect::<Result<_>>()?
    };
    Ok(Snapshot {
        available_mb: now.iter().map(|card| card.available_mb).collect(),
        contended: now.iter().map(|card| card.contended).collect(),
        ram_mb: (free + held_ram).min(usable_mb),
    })
}

fn nvidia(cards: &[Device], ours: &BTreeSet<u32>) -> Result<Vec<CardPressure>> {
    let all = pressure::parse_cards(&command(pressure::CARD_QUERY)?)?;
    let processes = command(pressure::PROCESS_QUERY)
        .and_then(|raw| pressure::parse_processes(&raw))
        .ok();
    let find = |card: &Device| {
        all.iter()
            .find(|row| row.uuid == card.uuid)
            .cloned()
            .context("The GPU is gone")
    };
    let cards: Vec<Card> = cards.iter().map(find).collect::<Result<_>>()?;
    Ok(pressure::measure(
        &cards,
        processes.as_deref(),
        ours,
        CONTENTION_MB,
    ))
}

/// AMD and Intel. Intel's tool on Linux lists processes, and the rest is worked out from totals.
fn other(card: &Device, added_mb: u64, ours: &BTreeSet<u32>) -> Result<CardPressure> {
    let now = read_card(card)?;
    if !now.uuid.is_empty() {
        if let Ok(raw) = command(pressure::XPU_PROCESS_QUERY) {
            let processes = pressure::parse_xpu_processes(&raw, now.index, &now.uuid);
            if processes.iter().any(|process| ours.contains(&process.pid)) || ours.is_empty() {
                let now = [now];
                return Ok(pressure::measure(&now, Some(&processes), ours, CONTENTION_MB)[0]);
            }
        }
    }
    Ok(pressure::estimate(&now, added_mb))
}

fn read_card(card: &Device) -> Result<Card> {
    if OS == "windows" {
        let bytes: f64 = command(pressure::WINDOWS_QUERY)?
            .trim()
            .parse()
            .context("Invalid GPU memory use")?;
        let used_mb = (bytes / (1024.0 * 1024.0)) as u64;
        return Ok(Card {
            index: card.index,
            uuid: String::new(),
            total_mb: card.memory_mb,
            used_mb,
        });
    }
    if let Ok(cards) = command(pressure::XPU_CARD_QUERY).and_then(|raw| pressure::parse_cards(&raw))
    {
        if let Some(found) = cards.into_iter().find(|row| row.uuid == card.uuid) {
            return Ok(found);
        }
    }
    let from_driver = pressure::read_sysfs(Path::new("/sys/class/drm")).unwrap_or_default();
    if let Some(found) = pressure::by_size(&from_driver, card.memory_mb) {
        return Ok(found);
    }
    let cards = pressure::parse_rocm(&command(pressure::ROCM_QUERY)?)?;
    cards
        .into_iter()
        .find(|row| row.index == card.index)
        .context("The GPU is gone")
}

/// Run the best downloaded setup at `ADDRESS` until `stop` finishes. The model is always stopped
/// before this returns. Dropping the future stops it too.
pub async fn serve(
    dir: PathBuf,
    status: watch::Sender<Status>,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let hardware = hardware().await?;
    serve_on(hardware, &dir, status, stop).await
}

pub(crate) async fn serve_on(
    hardware: Hardware,
    dir: &Path,
    status: watch::Sender<Status>,
    stop: impl Future<Output = ()>,
) -> Result<()> {
    let rungs: Vec<_> = choose::ladder(&hardware)?
        .into_iter()
        .filter(|rung| installed(dir, rung.model))
        .collect();
    ensure!(
        !rungs.is_empty(),
        "No model is downloaded yet. Run setup first"
    );
    let listener = TcpListener::bind(ADDRESS)
        .await
        .with_context(|| format!("{ADDRESS} is already in use"))?;
    let client = download::client()?;
    let server = install::server(
        &client,
        &dir.join("llama.cpp"),
        OS,
        ARCH,
        backend(&hardware),
        |_| {},
    )
    .await?;
    // The address above is ours, so no other TurboFit is using this model.
    let (log, program) = (dir.join("llama.cpp.log"), server.clone());
    tokio::task::spawn_blocking(move || engine::stop_leftover(&log, &program, command)).await??;
    let (pool, cards) = (hardware.pool(), choose::cards(&hardware));
    let (seen, active) = (status.subscribe(), Active::default());
    let mut control = Control {
        levels: rungs
            .iter()
            .map(|rung| rung.level(pool, cards.len()))
            .collect(),
        host: Computer {
            hardware,
            cards,
            rungs,
            dir: dir.to_owned(),
            server,
            engine: None,
            added_mb: 0,
        },
        timing: Timing::default(),
        status,
        active: active.clone(),
    };
    let result = tokio::select! {
        result = control.run() => result,
        result = server::serve(listener, seen, active, std::future::pending()) => result,
        () = stop => Ok(()),
    };
    control.host.stop().await?;
    result
}

pub(crate) mod control {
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
}

pub mod cli {
    //! `turbofit scan`, `setup` and `serve`.
    use crate::{
        choose::{self, Rung},
        hardware::Hardware,
        local::{self, Offer},
        server::Status,
    };
    use anyhow::{Result, bail};
    use serde_json::{Value, json};
    use std::{
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };
    use tokio::sync::watch;

    const HELP: &str = "turbofit scan | setup DIR [--download] | serve DIR";

    pub async fn run(args: impl Iterator<Item = String>) -> Result<()> {
        let args: Vec<_> = args.collect();
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        match args[..] {
            ["scan"] => println!("{}", scan(&local::hardware().await?)),
            ["setup", dir] => println!(
                "{}",
                plan(&local::offer(&local::hardware().await?, Path::new(dir))?)
            ),
            ["setup", dir, "--download"] => setup(dir.into()).await?,
            ["serve", dir] => serve(dir.into()).await?,
            _ => bail!(HELP),
        }
        Ok(())
    }

    fn describe(rung: &Rung) -> Value {
        json!({
            "model": rung.model.id, "name": rung.model.name, "context": rung.plan.context,
            "gpu_mb": rung.plan.vram_bytes / 1_048_576, "ram_mb": rung.plan.ram_bytes / 1_048_576,
            "expert_layers_in_ram": rung.plan.cpu_expert_layers, "gpus_used": rung.split.len().max(1),
        })
    }

    fn scan(hardware: &Hardware) -> Value {
        let gpus: Vec<_> = hardware
            .devices
            .iter()
            .map(|gpu| json!({"name": gpu.name, "memory_mb": gpu.memory_mb}))
            .collect();
        let (setups, problem) = match choose::ladder(hardware) {
            Ok(rungs) => (rungs.iter().map(describe).collect(), None),
            Err(problem) => (Vec::new(), Some(problem.to_string())),
        };
        json!({"ram_mb": hardware.ram_mb, "gpus": gpus, "setups": setups, "problem": problem})
    }

    /// What setup would fetch. Nothing is downloaded without `--download`.
    fn plan(offer: &Offer) -> Value {
        let (needed, next) = if offer.installed {
            (0, "Run turbofit serve")
        } else {
            (offer.download_bytes, "Add --download to fetch this model")
        };
        json!({
            "recommended": offer.id, "name": offer.name, "context": offer.context,
            "memory_mb": offer.memory_bytes / 1_048_576, "download_bytes": needed, "next": next,
        })
    }

    async fn setup(dir: PathBuf) -> Result<()> {
        let total = local::check(dir.clone()).await?.download_bytes;
        let shown = AtomicU64::new(u64::MAX);
        let offer = local::fetch(dir, |bytes| {
            let percent = bytes.saturating_mul(100) / total.max(1);
            if shown.swap(percent, Ordering::Relaxed) != percent {
                eprintln!("{percent}%");
            }
        })
        .await?;
        println!(
            "{}",
            json!({"installed": offer.id, "next": "Run turbofit serve"})
        );
        Ok(())
    }

    /// Wait until the user or the system asks this program to stop.
    async fn interrupted() -> Result<()> {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let (mut end, mut hang_up) = (
                signal(SignalKind::terminate())?,
                signal(SignalKind::hangup())?,
            );
            tokio::select! {
                result = tokio::signal::ctrl_c() => result?,
                _ = end.recv() => {}
                _ = hang_up.recv() => {}
            }
        }
        #[cfg(windows)]
        {
            use tokio::signal::windows::{ctrl_close, ctrl_shutdown};
            let (mut close, mut shutdown) = (ctrl_close()?, ctrl_shutdown()?);
            tokio::select! {
                result = tokio::signal::ctrl_c() => result?,
                _ = close.recv() => {}
                _ = shutdown.recv() => {}
            }
        }
        Ok(())
    }

    async fn serve(dir: PathBuf) -> Result<()> {
        let (status, mut seen) = watch::channel(Status::Loading);
        let stop = async {
            // A failed signal setup must not leave the model without a way to stop it.
            let _ = interrupted().await;
        };
        let report = async {
            loop {
                println!("{}", describe_status(&seen.borrow_and_update().clone()));
                if seen.changed().await.is_err() {
                    return std::future::pending::<Result<()>>().await;
                }
            }
        };
        tokio::select! {
            result = local::serve(dir, status, stop) => result,
            result = report => result,
        }
    }

    fn describe_status(status: &Status) -> Value {
        match status {
            Status::Loading => json!({"status": "loading"}),
            Status::Yielded => {
                json!({"status": "unloaded", "reason": "Another program is using the memory"})
            }
            Status::Ready { model, context, .. } => {
                json!({"status": "ready", "address": local::ADDRESS, "model": model, "context": context})
            }
            Status::Failed(reason) => json!({"status": "failed", "reason": reason}),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn setup_only_reports_the_download_until_it_is_requested() {
            let mut offer = Offer {
                id: "m",
                name: "M",
                context: 65536,
                memory_bytes: 1,
                download_bytes: 9,
                installed: false,
            };
            assert_eq!(plan(&offer)["download_bytes"], 9);
            offer.installed = true;
            assert_eq!(plan(&offer)["download_bytes"], 0);
        }

        #[test]
        fn a_scan_explains_why_nothing_fits() {
            let computer = |ram_gb: u64| Hardware {
                ram_mb: ram_gb * 1024,
                devices: vec![],
            };
            let small = scan(&computer(8));
            assert!(small["setups"].as_array().unwrap().is_empty() && small["problem"].is_string());
            assert!(scan(&computer(128))["problem"].is_null());
        }

        #[tokio::test]
        async fn unknown_commands_show_the_usage() {
            assert_eq!(
                run(["nonsense".to_owned()].into_iter())
                    .await
                    .unwrap_err()
                    .to_string(),
                HELP
            );
            assert_eq!(describe_status(&Status::Yielded)["status"], "unloaded");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn computer(ram_gb: u64) -> Hardware {
        Hardware {
            ram_mb: ram_gb * 1024,
            devices: vec![],
        }
    }

    #[test]
    fn an_offer_reports_the_download_and_writes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let shown = offer(&computer(128), root.path()).unwrap();
        assert!(shown.download_bytes > 20_000_000_000 && !shown.installed);
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_partial_download_counts_towards_the_space_needed() {
        let root = tempfile::tempdir().unwrap();
        let model = best(&computer(16)).unwrap().model;
        assert_eq!(downloaded(root.path(), model), 0);
        std::fs::create_dir(models(root.path())).unwrap();
        std::fs::write(
            models(root.path()).join(format!("{}.part", model.weights.path)),
            [0; 100],
        )
        .unwrap();
        std::fs::write(models(root.path()).join("other.gguf"), [0; 50]).unwrap();
        assert_eq!(downloaded(root.path(), model), 100);
        assert!(!installed(root.path(), model));
    }

    #[test]
    fn cards_are_numbered_without_integrated_ones() {
        let card = |index| Device {
            index,
            uuid: index.to_string(),
            name: "Card".into(),
            backend: Backend::Vulkan,
            memory_mb: 1,
        };
        let devices = [card(1), card(3)];
        assert_eq!(
            (
                place_of(&devices, &devices[0]),
                place_of(&devices, &devices[1])
            ),
            (0, 1)
        );
    }

    #[tokio::test]
    async fn serving_without_a_model_says_what_to_do() {
        let root = tempfile::tempdir().unwrap();
        let (status, _seen) = watch::channel(Status::Loading);
        let error = serve_on(computer(128), root.path(), status, std::future::pending())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("setup"), "{error}");
    }

    #[test]
    fn the_desktop_can_run_these_on_any_thread() {
        fn send<T: Send>(_: T) {}
        let (status, _seen) = watch::channel(Status::Loading);
        send(serve(PathBuf::new(), status, std::future::pending()));
        send(fetch(PathBuf::new(), |_| {}));
        send(check(PathBuf::new()));
    }
}
