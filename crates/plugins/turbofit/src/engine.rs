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
    /// The cards to use when the computer has separate GPU memory, largest first.
    pub cards: Vec<Device>,
    /// The first card's place among the cards llama.cpp lists, for cards without NVIDIA IDs.
    pub main_gpu: usize,
    /// Bytes for each card, or empty to use only the first.
    pub split: Vec<u64>,
}

impl Launch {
    /// The NVIDIA cards llama.cpp may see, in `split` order.
    fn visible(&self) -> Option<String> {
        let used = self.split.len().max(1);
        let ids: Vec<_> = self
            .cards
            .iter()
            .take(used)
            .filter(|card| card.backend == Backend::Cuda)
            .collect();
        (!ids.is_empty()).then(|| {
            ids.iter()
                .map(|card| card.uuid.as_str())
                .collect::<Vec<_>>()
                .join(",")
        })
    }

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
        if !self.split.is_empty() {
            let shares: Vec<_> = self
                .split
                .iter()
                .map(|bytes| (bytes / (1024 * 1024)).to_string())
                .collect();
            args.extend([
                "--split-mode".into(),
                "layer".into(),
                "--tensor-split".into(),
                shares.join(",").into(),
            ]);
        } else if self
            .cards
            .first()
            .is_some_and(|card| card.backend != Backend::Cuda)
        {
            args.extend([
                "--split-mode".into(),
                "none".into(),
                "--main-gpu".into(),
                self.main_gpu.to_string().into(),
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
    /// Names the running process, so a later start can find it if this program is killed.
    record: PathBuf,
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
        if let Some(visible) = launch.visible() {
            command.env("CUDA_VISIBLE_DEVICES", visible);
        }
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let child = command.spawn().context("Start llama.cpp")?;
        let record = record_path(log);
        let mut engine = Self {
            child,
            record,
            port,
        };
        if let Some(pid) = engine.pid() {
            std::fs::write(&engine.record, pid.to_string()).context("Record the running model")?;
        }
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
        match std::fs::remove_file(&self.record) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

fn record_path(log: &Path) -> PathBuf {
    log.with_extension("pid")
}

/// Stop a model left behind when this program was killed. `run` executes one command and returns
/// its output. The process is stopped only if it is still our own server program.
pub fn stop_leftover(
    log: &Path,
    server: &Path,
    run: impl Fn(&[&str]) -> Result<String>,
) -> Result<()> {
    let record = record_path(log);
    let Ok(pid) = std::fs::read_to_string(&record) else {
        return Ok(());
    };
    let pid: u32 = pid.trim().parse().context("Invalid process record")?;
    let pid = pid.to_string();
    let find = format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').ExecutablePath");
    let (look, stop) = if cfg!(windows) {
        (
            vec![
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &find,
            ],
            vec!["taskkill.exe", "/F", "/PID", &pid],
        )
    } else {
        (
            vec!["/bin/ps", "-p", &pid, "-o", "command="],
            vec!["/bin/kill", "-KILL", &pid],
        )
    };
    // `ps` fails when the process is gone, which needs no action.
    if run(&look).is_ok_and(|command| is_program(command.trim(), server)) {
        run(&stop).context("Stop the model left running earlier")?;
    }
    Ok(std::fs::remove_file(record)?)
}

fn is_program(command: &str, server: &Path) -> bool {
    let server = server.to_string_lossy();
    command
        .strip_prefix(&*server)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
}

fn free_port() -> Result<u16> {
    Ok(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
        .local_addr()?
        .port())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use anyhow::ensure;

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
            cards: Vec::new(),
            main_gpu: 0,
            split: Vec::new(),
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

    #[cfg(unix)]
    #[test]
    fn a_leftover_model_is_stopped_but_another_program_is_not() {
        let run = |args: &[&str]| {
            let output = std::process::Command::new(args[0])
                .args(&args[1..])
                .output()?;
            ensure!(output.status.success(), "failed");
            Ok(String::from_utf8(output.stdout)?)
        };
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("llama.cpp.log");
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let record = || std::fs::write(record_path(&log), child.id().to_string()).unwrap();
        record();
        stop_leftover(&log, Path::new("/bin/slee"), run).unwrap();
        record();
        // Still running: the different name above must not have stopped it.
        assert!(
            run(&["/bin/ps", "-p", &child.id().to_string(), "-o", "command="])
                .unwrap()
                .contains("sleep 60")
        );
        stop_leftover(&log, Path::new("/bin/sleep"), run).unwrap();
        assert!(!child.wait().unwrap().success());
        assert!(!record_path(&log).exists());
        stop_leftover(&log, Path::new("/bin/sleep"), run).unwrap();
    }

    #[test]
    fn cards_are_chosen_by_id_and_split_by_size() {
        let card = |uuid: &str, backend| Device {
            index: 3,
            uuid: uuid.into(),
            name: "Card".into(),
            backend,
            memory_mb: 1,
        };
        let mut pair = launch(0, true);
        pair.cards = vec![card("GPU-a", Backend::Cuda), card("GPU-b", Backend::Cuda)];
        assert_eq!(pair.visible().unwrap(), "GPU-a");
        pair.split = vec![3 * 1024 * 1024, 1024 * 1024];
        assert_eq!(pair.visible().unwrap(), "GPU-a,GPU-b");
        let args: Vec<_> = pair
            .args(1)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        assert!(
            args.join(" ")
                .contains("--split-mode layer --tensor-split 3,1")
        );
        let mut amd = launch(0, true);
        (amd.cards, amd.main_gpu) = (vec![card("x", Backend::Vulkan)], 1);
        let args: Vec<_> = amd
            .args(1)
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        assert!(amd.visible().is_none() && args.join(" ").contains("--main-gpu 1"));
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
