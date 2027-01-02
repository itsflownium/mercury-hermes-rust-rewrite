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

pub mod gguf {
    //! Measure a GGUF model from its header, without reading the weights.
    use anyhow::{Context, Result, bail, ensure};
    use std::{
        collections::BTreeSet,
        fs::File,
        io::{self, BufReader, Read},
        path::{Path, PathBuf},
    };

    const MAX_STRING: u64 = 64 * 1024;
    const MAX_ENTRIES: u64 = 1_000_000;
    const ARRAY: u32 = 9;

    /// The sizes needed to plan a launch, summed across every shard.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct Footprint {
        pub total_bytes: u64,
        /// Mixture-of-experts weights, which can stay in system memory.
        pub expert_bytes: u64,
        pub expert_layers: u32,
    }

    pub fn measure(path: &Path) -> Result<Footprint> {
        let mut sum = Footprint::default();
        let mut layers = BTreeSet::new();
        for shard in shards(path)? {
            let file =
                File::open(&shard).with_context(|| format!("Open model file {}", shard.display()))?;
            let size = file.metadata()?.len();
            let tensors = read_header(BufReader::new(file), size)
                .with_context(|| format!("Read model file {}", shard.display()))?;
            sum.total_bytes += size;
            for tensor in tensors.iter().filter(|tensor| is_expert(&tensor.name)) {
                sum.expert_bytes += tensor.bytes;
                layers.extend(layer(&tensor.name));
            }
        }
        sum.expert_layers = u32::try_from(layers.len())?;
        Ok(sum)
    }

    /// Every file of a split model, in order. A missing part is an error.
    pub fn shards(path: &Path) -> Result<Vec<PathBuf>> {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid model file name")?;
        let Some((stem, count)) = split_name(name) else {
            return Ok(vec![path.to_owned()]);
        };
        (1..=count)
            .map(|part| {
                let shard = path.with_file_name(format!("{stem}-{part:05}-of-{count:05}.gguf"));
                ensure!(shard.is_file(), "Missing model part {part} of {count}");
                Ok(shard)
            })
            .collect()
    }

    fn split_name(name: &str) -> Option<(&str, u32)> {
        let (rest, count) = name.strip_suffix(".gguf")?.rsplit_once("-of-")?;
        let (stem, part) = rest.rsplit_once('-')?;
        let digits = |text: &str| text.len() == 5 && text.bytes().all(|byte| byte.is_ascii_digit());
        (digits(part) && digits(count)).then(|| Some((stem, count.parse().ok()?)))?
    }

    #[derive(Debug)]
    struct Tensor {
        name: String,
        offset: u64,
        bytes: u64,
    }

    struct Header<R> {
        input: R,
        at: u64,
    }

    impl<R: Read> Header<R> {
        fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
            let mut bytes = [0; N];
            self.input
                .read_exact(&mut bytes)
                .context("The GGUF header is cut short")?;
            self.at += N as u64;
            Ok(bytes)
        }
        fn u32(&mut self) -> Result<u32> {
            Ok(u32::from_le_bytes(self.bytes()?))
        }
        fn u64(&mut self) -> Result<u64> {
            Ok(u64::from_le_bytes(self.bytes()?))
        }
        fn skip(&mut self, count: u64) -> Result<()> {
            let skipped = io::copy(&mut self.input.by_ref().take(count), &mut io::sink())?;
            ensure!(skipped == count, "The GGUF header is cut short");
            self.at = self.at.checked_add(count).context("Invalid GGUF header")?;
            Ok(())
        }
        fn string(&mut self) -> Result<String> {
            let length = self.u64()?;
            ensure!(length <= MAX_STRING, "A GGUF name is too long");
            let mut bytes = vec![0; usize::try_from(length)?];
            self.input
                .read_exact(&mut bytes)
                .context("The GGUF header is cut short")?;
            self.at += length;
            String::from_utf8(bytes).context("A GGUF name is not UTF-8")
        }
        fn skip_value(&mut self, kind: u32) -> Result<()> {
            match (kind, scalar_size(kind)) {
                (_, Some(size)) => self.skip(size),
                (8, _) => {
                    let length = self.u64()?;
                    self.skip(length)
                }
                (ARRAY, _) => self.skip_array(),
                _ => bail!("Unknown GGUF value type {kind}"),
            }
        }
        fn skip_array(&mut self) -> Result<()> {
            let (kind, count) = (self.u32()?, self.u64()?);
            ensure!(kind != ARRAY, "Nested GGUF arrays are not supported");
            if let Some(size) = scalar_size(kind) {
                return self.skip(size.checked_mul(count).context("Invalid GGUF array")?);
            }
            for _ in 0..count {
                self.skip_value(kind)?;
            }
            Ok(())
        }
    }

    fn scalar_size(kind: u32) -> Option<u64> {
        match kind {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4..=6 => Some(4),
            10..=12 => Some(8),
            _ => None,
        }
    }

    fn read_header(input: impl Read, file_size: u64) -> Result<Vec<Tensor>> {
        let mut header = Header { input, at: 0 };
        ensure!(&header.bytes::<4>()? == b"GGUF", "This is not a GGUF model");
        let version = header.u32()?;
        ensure!(
            matches!(version, 2 | 3),
            "Unsupported GGUF version {version}"
        );
        let (tensor_count, value_count) = (header.u64()?, header.u64()?);
        ensure!(
            tensor_count <= MAX_ENTRIES && value_count <= MAX_ENTRIES,
            "The GGUF header is too large"
        );
        let mut alignment = 32;
        for _ in 0..value_count {
            let (key, kind) = (header.string()?, header.u32()?);
            if key == "general.alignment" && kind == 4 {
                alignment = u64::from(header.u32()?).max(1);
            } else {
                header.skip_value(kind)?;
            }
        }
        let mut tensors = Vec::new();
        for _ in 0..tensor_count {
            let (name, dimensions) = (header.string()?, header.u32()?);
            ensure!(dimensions <= 8, "A GGUF tensor has too many dimensions");
            header.skip(u64::from(dimensions) * 8 + 4)?;
            tensors.push(Tensor {
                name,
                offset: header.u64()?,
                bytes: 0,
            });
        }
        let data = header.at.next_multiple_of(alignment);
        size_tensors(
            &mut tensors,
            file_size
                .checked_sub(data)
                .context("The GGUF file is cut short")?,
        )?;
        Ok(tensors)
    }

    /// Tensors are packed in order, so the gap to the next one is its size for any quantization.
    fn size_tensors(tensors: &mut [Tensor], data_bytes: u64) -> Result<()> {
        tensors.sort_by_key(|tensor| tensor.offset);
        let mut end = data_bytes;
        for tensor in tensors.iter_mut().rev() {
            tensor.bytes = end
                .checked_sub(tensor.offset)
                .context("A GGUF tensor is outside the file")?;
            end = tensor.offset;
        }
        Ok(())
    }

    fn is_expert(name: &str) -> bool {
        const NAMES: &[&str] = &[
            "ffn_gate_exp",
            "ffn_up_exp",
            "ffn_down_exp",
            "ffn_gateexp",
            "ffn_upexp",
            "ffn_downexp",
            "ffn_gate_expert",
            "ffn_up_expert",
            "ffn_down_expert",
            "ffn_expert",
            "expert_gate",
            "expert_up",
            "expert_down",
        ];
        name.split('.').any(|part| {
            let single = part.strip_suffix('s').unwrap_or(part);
            NAMES.iter().any(|known| {
                single
                    .strip_suffix(known)
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('_'))
            })
        })
    }

    fn layer(name: &str) -> Option<u32> {
        let mut parts = name.split('.');
        parts.find(|part| *part == "blk")?;
        parts.next()?.parse().ok()
    }

    #[cfg(test)]
    pub(crate) mod tests {
        use super::*;

        fn text(out: &mut Vec<u8>, value: &str) {
            out.extend((value.len() as u64).to_le_bytes());
            out.extend(value.as_bytes());
        }

        /// A tiny made-up model: a header plus zeroes where weights would be.
        pub(crate) fn model(tensors: &[(&str, u64)]) -> Vec<u8> {
            let mut out = b"GGUF".to_vec();
            out.extend(3u32.to_le_bytes());
            out.extend((tensors.len() as u64).to_le_bytes());
            out.extend(3u64.to_le_bytes());
            text(&mut out, "general.alignment");
            out.extend(4u32.to_le_bytes());
            out.extend(64u32.to_le_bytes());
            text(&mut out, "general.name");
            out.extend(8u32.to_le_bytes());
            text(&mut out, "fixture");
            text(&mut out, "tokenizer.ggml.tokens");
            out.extend(ARRAY.to_le_bytes());
            out.extend(8u32.to_le_bytes());
            out.extend(2u64.to_le_bytes());
            text(&mut out, "a");
            text(&mut out, "bc");
            let mut offset = 0u64;
            for (name, bytes) in tensors {
                text(&mut out, name);
                out.extend(1u32.to_le_bytes());
                out.extend(bytes.to_le_bytes());
                out.extend(0u32.to_le_bytes());
                out.extend(offset.to_le_bytes());
                offset += bytes;
            }
            out.resize(out.len().next_multiple_of(64) + offset as usize, 0);
            out
        }

        #[test]
        fn expert_bytes_and_layers_are_summed_across_parts() {
            let root = tempfile::tempdir().unwrap();
            let first = root.path().join("m-00001-of-00002.gguf");
            let one = model(&[("token_embd.weight", 64), ("blk.0.ffn_up_exps.weight", 128)]);
            std::fs::write(&first, &one).unwrap();
            assert!(
                measure(&first)
                    .unwrap_err()
                    .to_string()
                    .contains("Missing model part 2")
            );
            let two = model(&[
                ("blk.1.ffn_gate_inp.weight", 64),
                ("blk.1.ffn_down_exps.weight", 192),
            ]);
            std::fs::write(root.path().join("m-00002-of-00002.gguf"), &two).unwrap();
            let expected = Footprint {
                total_bytes: (one.len() + two.len()) as u64,
                expert_bytes: 320,
                expert_layers: 2,
            };
            assert_eq!(measure(&first).unwrap(), expected);
        }

        #[test]
        fn only_expert_weights_count_as_experts() {
            for name in [
                "blk.3.ffn_gate_exps.weight",
                "blk.3.ffn_up_expert.weight",
                "blk.3.ffn_experts",
            ] {
                assert!(is_expert(name), "{name}");
            }
            for name in [
                "blk.3.ffn_gate_inp.weight",
                "blk.3.moe_gate.weight",
                "blk.3.ffn_up.weight",
                "output.weight",
            ] {
                assert!(!is_expert(name), "{name}");
            }
            assert_eq!(
                (layer("blk.12.ffn_up_exps.weight"), layer("output.weight")),
                (Some(12), None)
            );
        }

        #[test]
        fn damaged_files_are_errors() {
            let good = model(&[("blk.0.ffn_up_exps.weight", 64)]);
            for length in 0..good.len() - 64 {
                assert!(
                    read_header(&good[..length], length as u64).is_err(),
                    "{length}"
                );
            }
            assert!(read_header(&b"NOPE"[..], 4).is_err());
            let mut huge = good.clone();
            huge[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
            assert!(read_header(&huge[..], huge.len() as u64).is_err());
        }
    }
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
