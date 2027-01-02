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
