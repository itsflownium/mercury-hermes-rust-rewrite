//! `turbofit scan`, `setup` and `serve`.
use crate::{
    catalog::Model,
    choose::{self, Rung},
    control::{Control, Host},
    download,
    engine::{self, Engine, Launch},
    hardware::{self, Backend, Device, Hardware, Pool},
    install,
    policy::{Snapshot, Timing},
    pressure,
    server::{self, Active, Status},
    system,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env::consts::{ARCH, OS},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch};

const HELP: &str = "turbofit scan | setup DIR [--download] | serve DIR";
/// TurboFit's own port, so existing clients keep working.
const ADDRESS: &str = "127.0.0.1:8091";
const LOAD_LIMIT: Duration = Duration::from_secs(900);
/// Another program using this much GPU memory is doing real work. The same limit as TurboFit.
const CONTENTION_MB: u64 = 512;

pub async fn run(args: impl Iterator<Item = String>) -> Result<()> {
    let args: Vec<_> = args.collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let hardware = || async { tokio::task::spawn_blocking(probe).await? };
    match args[..] {
        ["scan"] => println!("{}", scan(&hardware().await?)),
        ["setup", dir] => println!("{}", plan(&hardware().await?, Path::new(dir))?),
        ["setup", dir, "--download"] => setup(&hardware().await?, Path::new(dir)).await?,
        ["serve", dir] => serve(hardware().await?, Path::new(dir)).await?,
        _ => bail!(HELP),
    }
    Ok(())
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

fn probe() -> Result<Hardware> {
    let memory = system::memory(OS, command)?;
    hardware::probe(OS, ARCH, memory.total_mb, command)
}

fn describe(rung: &Rung) -> Value {
    json!({
        "model": rung.model.id, "name": rung.model.name, "context": rung.plan.context,
        "gpu_mb": rung.plan.vram_bytes / 1_048_576, "ram_mb": rung.plan.ram_bytes / 1_048_576,
        "expert_layers_in_ram": rung.plan.cpu_expert_layers,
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

fn best(hardware: &Hardware) -> Result<Rung> {
    choose::ladder(hardware)?
        .into_iter()
        .next()
        .context("No supported model fits this computer")
}

/// What setup would fetch. Nothing is downloaded without `--download`.
fn plan(hardware: &Hardware, dir: &Path) -> Result<Value> {
    let rung = best(hardware)?;
    let needed = if installed(dir, rung.model) {
        0
    } else {
        rung.model.footprint.total_bytes
    };
    Ok(
        json!({"recommended": describe(&rung), "download_bytes": needed, "next": "Add --download to fetch this model"}),
    )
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

async fn setup(hardware: &Hardware, dir: &Path) -> Result<()> {
    let (rung, client) = (best(hardware)?, download::client()?);
    install::server(
        &client,
        &dir.join("llama.cpp"),
        OS,
        ARCH,
        backend(hardware),
        |_| {},
    )
    .await?;
    let base = format!(
        "https://huggingface.co/{}/resolve/{}",
        rung.model.repository, rung.model.revision
    );
    for asset in rung.model.assets() {
        let shown = std::cell::Cell::new(u64::MAX);
        let progress = |bytes: u64| {
            let percent = bytes.saturating_mul(100) / asset.bytes;
            if shown.replace(percent) != percent {
                eprintln!("{} {percent}%", asset.path);
            }
        };
        download::fetch(&client, &base, asset, &models(dir), progress).await?;
    }
    println!(
        "{}",
        json!({"installed": rung.model.id, "next": "Run turbofit serve"})
    );
    Ok(())
}

struct Computer {
    hardware: Hardware,
    card: Option<Device>,
    rungs: Vec<Rung>,
    dir: PathBuf,
    server: PathBuf,
    engine: Option<Engine>,
}

impl Host for Computer {
    async fn start(&mut self, at: usize) -> Result<Status> {
        let rung = self.rungs[at];
        let launch = Launch {
            server: self.server.clone(),
            model: models(&self.dir).join(rung.model.weights.path),
            projector: rung
                .model
                .projector
                .as_ref()
                .map(|asset| models(&self.dir).join(asset.path)),
            alias: rung.model.id.into(),
            plan: rung.plan,
            gpu: !self.hardware.devices.is_empty(),
            card: self.card.clone(),
        };
        let engine = Engine::start(&launch, &self.dir.join("llama.cpp.log"), LOAD_LIMIT).await?;
        let port = engine.port;
        self.engine = Some(engine);
        Ok(Status::Ready {
            port,
            model: rung.model.id.into(),
            context: rung.plan.context,
        })
    }

    async fn stop(&mut self) -> Result<()> {
        match self.engine.take() {
            Some(mut engine) => engine.stop().await,
            None => Ok(()),
        }
    }

    fn running(&mut self) -> bool {
        self.engine.as_mut().is_some_and(Engine::running)
    }

    async fn sample(&mut self, loaded: Option<usize>) -> Option<Snapshot> {
        let held = loaded.map(|at| self.rungs[at].level(self.hardware.pool()));
        let ours = self.engine.iter().filter_map(Engine::pid).collect();
        let (usable, card) = (self.hardware.usable_ram_mb(), self.card.clone());
        let read = move || sample(usable, card.as_ref(), held, &ours);
        tokio::task::spawn_blocking(read).await.ok()?.ok()
    }
}

/// Memory our model holds counts as available, because it can be reused for the next setup.
fn sample(
    usable_mb: u64,
    card: Option<&Device>,
    held: Option<crate::policy::Level>,
    ours: &BTreeSet<u32>,
) -> Result<Snapshot> {
    let (held_gpu, held_ram) =
        held.map_or((0, 0), |level| (level.vram_mb.iter().sum(), level.ram_mb));
    let free = system::memory(OS, command)?.free_mb;
    let Some(card) = card else {
        let available = (free + held_gpu).min(usable_mb);
        return Ok(Snapshot {
            available_mb: vec![available],
            contended: vec![false],
            ram_mb: 0,
        });
    };
    ensure!(
        card.backend == Backend::Cuda,
        "GPU use can only be measured on NVIDIA cards so far"
    );
    let cards = pressure::parse_cards(&command(pressure::CARD_QUERY)?)?;
    let processes = command(pressure::PROCESS_QUERY)
        .and_then(|raw| pressure::parse_processes(&raw))
        .ok();
    let cards: Vec<_> = cards
        .into_iter()
        .filter(|row| row.uuid == card.uuid)
        .collect();
    let now = *pressure::measure(&cards, processes.as_deref(), ours, CONTENTION_MB)
        .first()
        .context("The GPU is gone")?;
    Ok(Snapshot {
        available_mb: vec![now.available_mb],
        contended: vec![now.contended],
        ram_mb: (free + held_ram).min(usable_mb),
    })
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

async fn serve(hardware: Hardware, dir: &Path) -> Result<()> {
    let rungs: Vec<_> = choose::ladder(&hardware)?
        .into_iter()
        .filter(|rung| installed(dir, rung.model))
        .collect();
    ensure!(
        !rungs.is_empty(),
        "No model is downloaded yet. Run turbofit setup DIR --download"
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
    let pool = hardware.pool();
    let card = match pool {
        Pool::Dedicated => hardware
            .devices
            .iter()
            .max_by_key(|device| device.memory_mb)
            .cloned(),
        Pool::Cpu | Pool::Unified => None,
    };
    let (status, seen) = watch::channel(Status::Loading);
    let active = Active::default();
    let mut control = Control {
        levels: rungs.iter().map(|rung| rung.level(pool)).collect(),
        host: Computer {
            hardware,
            card,
            rungs,
            dir: dir.to_owned(),
            server,
            engine: None,
        },
        timing: Timing::default(),
        status,
        active: active.clone(),
    };
    println!("{}", json!({"listening": ADDRESS}));
    let result = tokio::select! {
        result = control.run() => result,
        result = server::serve(listener, seen, active, std::future::pending()) => result,
        result = interrupted() => result,
    };
    control.host.stop().await?;
    result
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
    fn setup_only_reports_the_download_until_it_is_requested() {
        let root = tempfile::tempdir().unwrap();
        let shown = plan(&computer(128), root.path()).unwrap();
        assert!(shown["download_bytes"].as_u64().unwrap() > 20_000_000_000);
        assert_eq!(
            std::fs::read_dir(root.path()).unwrap().count(),
            0,
            "nothing was written"
        );
    }

    #[test]
    fn a_scan_explains_why_nothing_fits() {
        let small = scan(&computer(8));
        assert!(small["setups"].as_array().unwrap().is_empty() && small["problem"].is_string());
        assert!(scan(&computer(128))["problem"].is_null());
    }

    #[tokio::test]
    async fn serving_without_a_model_says_what_to_do() {
        let root = tempfile::tempdir().unwrap();
        let error = serve(computer(128), root.path())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("setup"), "{error}");
        assert!(run(["nonsense".to_owned()].into_iter()).await.is_err());
    }
}
