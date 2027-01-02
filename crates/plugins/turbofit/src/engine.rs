//! Run llama.cpp's server as a child process. Only the process started here is ever stopped.
use crate::{
    hardware::{Backend, Device},
    offload::Plan,
};
use anyhow::{Context, Result, bail};
use std::{
    ffi::OsString,
    fs::File,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::{Child, Command};

pub struct Launch {
    pub server: PathBuf,
    pub model: PathBuf,
    pub projector: Option<PathBuf>,
    pub alias: String,
    pub plan: Plan,
    pub gpu: bool,
    /// The one card to use when the computer has separate GPU memory.
    pub card: Option<Device>,
}

impl Launch {
    fn args(&self, port: u16) -> Vec<OsString> {
        let layers = if self.gpu { "999" } else { "0" };
        let (port, context) = (port.to_string(), self.plan.context.to_string());
        let mut args: Vec<OsString> = vec!["-m".into(), self.model.clone().into()];
        args.extend(
            [
                "--host",
                "127.0.0.1",
                "--port",
                &port,
                "--alias",
                &self.alias,
                "-c",
                &context,
                "-ngl",
                layers,
                "--fit",
                "off",
                "-fa",
                "on",
                "--jinja",
                "--parallel",
                "1",
            ]
            .map(OsString::from),
        );
        if self.plan.cpu_expert_layers > 0 {
            args.extend([
                "--n-cpu-moe".into(),
                self.plan.cpu_expert_layers.to_string().into(),
            ]);
        }
        if let Some(card) = self
            .card
            .as_ref()
            .filter(|card| card.backend != Backend::Cuda)
        {
            args.extend([
                "--split-mode".into(),
                "none".into(),
                "--main-gpu".into(),
                card.index.to_string().into(),
            ]);
        }
        if let Some(projector) = &self.projector {
            args.extend(["--mmproj".into(), projector.clone().into()]);
        }
        args
    }
}

pub struct Engine {
    child: Child,
    pub port: u16,
}

impl Engine {
    /// Start the server and wait until the model has loaded. A failed start leaves nothing running.
    pub async fn start(launch: &Launch, log: &Path, limit: Duration) -> Result<Self> {
        let port = free_port()?;
        let output = File::create(log).context("Create the model log")?;
        let mut command = Command::new(&launch.server);
        command
            .args(launch.args(port))
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output)
            .kill_on_drop(true);
        if let Some(card) = launch
            .card
            .as_ref()
            .filter(|card| card.backend == Backend::Cuda)
        {
            command.env("CUDA_VISIBLE_DEVICES", &card.uuid);
        }
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let child = command.spawn().context("Start llama.cpp")?;
        let mut engine = Self { child, port };
        match tokio::time::timeout(limit, engine.loaded()).await {
            Ok(Ok(())) => Ok(engine),
            Ok(Err(error)) => {
                engine.stop().await?;
                Err(error.context(format!("See {}", log.display())))
            }
            Err(_) => {
                engine.stop().await?;
                bail!(
                    "The model did not finish loading in time. See {}",
                    log.display()
                )
            }
        }
    }

    pub fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    async fn loaded(&mut self) -> Result<()> {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?;
        let url = format!("http://127.0.0.1:{}/health", self.port);
        loop {
            if let Some(status) = self.child.try_wait()? {
                bail!("llama.cpp stopped while loading the model ({status})");
            }
            // The server answers 503 until the model is ready.
            if client
                .get(&url)
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Stop the server and wait for it to exit, which frees its GPU memory.
    pub async fn stop(&mut self) -> Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.kill().await.context("Stop llama.cpp")?;
        }
        Ok(())
    }
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(cpu_expert_layers: u32, gpu: bool) -> Launch {
        Launch {
            server: std::env::current_exe().unwrap(),
            model: "m.gguf".into(),
            projector: Some("p.gguf".into()),
            alias: "qwen4".into(),
            plan: Plan {
                context: 65536,
                cpu_expert_layers,
                vram_bytes: 0,
                ram_bytes: 0,
            },
            gpu,
            card: None,
        }
    }

    #[test]
    fn launch_arguments_follow_the_plan_and_stay_on_this_computer() {
        let text = |launch: Launch| {
            launch
                .args(4321)
                .iter()
                .map(|arg| arg.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let split = text(launch(7, true));
        for part in [
            "-m m.gguf",
            "--host 127.0.0.1",
            "--port 4321",
            "-c 65536",
            "-ngl 999",
            "--n-cpu-moe 7",
            "--mmproj p.gguf",
        ] {
            assert!(split.contains(part), "{part}: {split}");
        }
        let cpu = text(launch(0, false));
        assert!(cpu.contains("-ngl 0") && !cpu.contains("--n-cpu-moe"));
    }

    /// The test program rejects llama.cpp's arguments and exits, like an engine that cannot load.
    #[tokio::test]
    async fn an_engine_that_exits_is_reported_without_waiting() {
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("engine.log");
        let start = Engine::start(&launch(0, false), &log, Duration::from_secs(60)).await;
        let error = format!("{:#}", start.err().expect("the start must fail"));
        assert!(
            error.contains("stopped while loading") && error.contains("engine.log"),
            "{error}"
        );
    }
}
