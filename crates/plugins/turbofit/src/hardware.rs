//! Hardware identity used to choose a model. Parsers take command output, so tests need no GPU.
use crate::hardware_vulkan::{VULKAN_QUERY, XPU_QUERY, parse_vulkan, parse_xpu};
use anyhow::{Context, Result, ensure};
use serde_json::Value;

pub const NVIDIA_QUERY: &[&str] = &[
    "nvidia-smi",
    "--query-gpu=index,uuid,name,memory.total,pci.bus_id",
    "--format=csv,noheader,nounits",
];
pub const ROCM_QUERY: &[&str] = &[
    "rocm-smi",
    "--showproductname",
    "--showuniqueid",
    "--showmeminfo",
    "vram",
    "--showbus",
    "--json",
];
const MIB: u64 = 1024 * 1024;
/// macOS keeps this much of the shared memory for itself.
const APPLE_RESERVE_MB: u64 = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Cuda,
    Rocm,
    Metal,
    /// Intel GPUs, and AMD GPUs on Windows.
    Vulkan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub backend: Backend,
    pub memory_mb: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pool {
    /// No accelerator: the model lives in system memory.
    Cpu,
    /// The GPU and the system share one memory pool, which must be counted once.
    Unified,
    Dedicated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hardware {
    pub ram_mb: u64,
    pub devices: Vec<Device>,
}

impl Hardware {
    pub fn pool(&self) -> Pool {
        if self.devices.is_empty() {
            Pool::Cpu
        } else if self.devices.iter().any(shares_system_memory) {
            Pool::Unified
        } else {
            Pool::Dedicated
        }
    }

    pub fn vram_mb(&self) -> u64 {
        self.devices.iter().map(|device| device.memory_mb).sum()
    }

    /// System memory left after a reserve for the OS and other programs.
    pub fn usable_ram_mb(&self) -> u64 {
        self.ram_mb
            .saturating_sub((self.ram_mb / 20).clamp(1024, 8192))
    }

    /// Memory a model can use, without counting a shared pool twice.
    pub fn usable_mb(&self) -> u64 {
        match self.pool() {
            Pool::Dedicated => self.usable_ram_mb() + self.vram_mb(),
            Pool::Cpu | Pool::Unified => self.usable_ram_mb(),
        }
    }
}

fn shares_system_memory(device: &Device) -> bool {
    let name = device.name.to_ascii_lowercase();
    device.backend == Backend::Metal
        || ["unified memory", "gb10", "dgx spark"]
            .iter()
            .any(|part| name.contains(part))
}

/// Probe this computer. `run` executes one command and returns its standard output.
pub fn probe(
    os: &str,
    arch: &str,
    ram_mb: u64,
    run: impl Fn(&[&str]) -> Result<String>,
) -> Result<Hardware> {
    ensure!(ram_mb > 0, "Could not read this computer's memory size");
    let mut devices = run(NVIDIA_QUERY)
        .and_then(|raw| parse_nvidia(&raw, ram_mb))
        .unwrap_or_default();
    if devices.is_empty() && os == "linux" {
        devices = run(ROCM_QUERY)
            .and_then(|raw| parse_rocm(&raw))
            .unwrap_or_default();
    }
    if devices.is_empty() && matches!(os, "linux" | "windows") {
        devices = probe_vulkan(os, &run);
    }
    if devices.is_empty() && os == "macos" && arch == "aarch64" {
        devices.push(Device {
            index: 0,
            uuid: "apple-unified-memory".into(),
            name: "Apple Silicon Unified Memory".into(),
            backend: Backend::Metal,
            memory_mb: ram_mb.saturating_sub(APPLE_RESERVE_MB).max(1),
        });
    }
    Ok(Hardware { ram_mb, devices })
}

/// Intel's own tool is trusted over Vulkan, which counts an integrated GPU's shared memory.
fn probe_vulkan(os: &str, run: &impl Fn(&[&str]) -> Result<String>) -> Vec<Device> {
    let intel = if os == "linux" {
        run(XPU_QUERY).and_then(|raw| parse_xpu(&raw)).ok()
    } else {
        None
    };
    intel.unwrap_or_else(|| {
        run(VULKAN_QUERY)
            .and_then(|raw| parse_vulkan(&raw))
            .unwrap_or_default()
    })
}

pub fn parse_nvidia(raw: &str, ram_mb: u64) -> Result<Vec<Device>> {
    let mut devices = Vec::new();
    for line in raw.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<_> = line.split(',').map(str::trim).collect();
        let [index, uuid, name, memory, _bus] = fields[..] else {
            anyhow::bail!("Unexpected nvidia-smi inventory row");
        };
        // Parts that share system memory, such as GB10, report no memory of their own.
        let memory_mb = match memory {
            "" | "N/A" | "[N/A]" => ram_mb,
            value => value.parse().context("Invalid nvidia-smi memory size")?,
        };
        devices.push(Device {
            index: index.parse().context("Invalid nvidia-smi GPU index")?,
            uuid: uuid.into(),
            name: name.into(),
            backend: Backend::Cuda,
            memory_mb,
        });
    }
    unique(devices)
}

pub fn parse_rocm(raw: &str) -> Result<Vec<Device>> {
    let payload: Value = serde_json::from_str(raw).context("Invalid rocm-smi JSON")?;
    let cards = payload.as_object().context("Expected a rocm-smi object")?;
    let mut devices = Vec::new();
    for (key, card) in cards {
        let Some(index) = key
            .strip_prefix("card")
            .and_then(|index| index.parse().ok())
        else {
            continue;
        };
        let text = |names: [&str; 2]| {
            names
                .iter()
                .find_map(|name| card[*name].as_str())
                .map(str::trim)
        };
        let bytes: u64 = text(["VRAM Total Memory (B)", "VRAM Total Memory"])
            .context("rocm-smi reported no memory size")?
            .parse()
            .context("Invalid rocm-smi memory size")?;
        devices.push(Device {
            index,
            uuid: text(["Unique ID", "Serial Number"])
                .context("rocm-smi reported no GPU ID")?
                .into(),
            name: text(["Card series", "Card model"])
                .context("rocm-smi reported no GPU name")?
                .into(),
            backend: Backend::Rocm,
            memory_mb: bytes / MIB,
        });
    }
    unique(devices)
}

pub(crate) fn unique(mut devices: Vec<Device>) -> Result<Vec<Device>> {
    devices.sort_by_key(|device| device.index);
    ensure!(
        devices.iter().all(|device| device.memory_mb > 0),
        "A GPU reported no memory"
    );
    for (at, device) in devices.iter().enumerate() {
        ensure!(
            devices[..at]
                .iter()
                .all(|other| other.index != device.index && other.uuid != device.uuid),
            "Two GPUs reported the same identity"
        );
    }
    Ok(devices)
}

pub mod vulkan {
    //! Intel GPUs through `xpu-smi`, and any other GPU through `vulkaninfo`.
    //! Integrated GPUs are left out: their memory is system memory, which is already counted.
    use crate::hardware::{Backend, Device, unique};
    use anyhow::{Context, Result, bail, ensure};

    pub const XPU_QUERY: &[&str] = &[
        "xpu-smi",
        "--query-gpu=index,uuid,name,pci.bus_id,memory.total,driver_version",
        "--format=csv,noheader,nounits",
    ];
    pub const VULKAN_QUERY: &[&str] = &["vulkaninfo"];
    /// Intel's integrated GPUs sit on the first PCI bus.
    const INTEGRATED_BUS: &str = "0000:00:";

    /// An empty list means the tool answered and found only integrated GPUs.
    pub fn parse_xpu(raw: &str) -> Result<Vec<Device>> {
        let mut devices = Vec::new();
        let mut rows = 0;
        for line in raw.lines().filter(|line| !line.trim().is_empty()) {
            let fields: Vec<_> = line.split(',').map(str::trim).collect();
            let [index, uuid, name, bus, memory, _driver] = fields[..] else {
                bail!("Unexpected xpu-smi inventory row")
            };
            rows += 1;
            let memory: f64 = memory.parse().context("Invalid xpu-smi memory size")?;
            ensure!(
                memory.is_finite() && memory >= 0.0,
                "Invalid xpu-smi memory size"
            );
            if !bus.starts_with(INTEGRATED_BUS) {
                devices.push(Device {
                    index: index.parse().context("Invalid xpu-smi GPU index")?,
                    uuid: uuid.into(),
                    name: name.into(),
                    backend: Backend::Vulkan,
                    memory_mb: memory.round() as u64,
                });
            }
        }
        ensure!(rows > 0, "xpu-smi listed no GPUs");
        unique(devices)
    }

    #[derive(Default)]
    struct Block {
        index: u32,
        name: String,
        uuid: String,
        discrete: bool,
        in_heaps: bool,
        heap_bytes: u64,
        local_bytes: u64,
    }

    pub fn parse_vulkan(raw: &str) -> Result<Vec<Device>> {
        let mut blocks: Vec<Block> = Vec::new();
        for line in raw.lines() {
            let header = line
                .strip_prefix("GPU")
                .and_then(|rest| rest.trim_end().strip_suffix(':')?.parse().ok());
            if let Some(index) = header {
                blocks.push(Block {
                    index,
                    ..Block::default()
                });
            } else if let Some(block) = blocks.last_mut() {
                read_line(block, line.trim());
            }
        }
        let devices = blocks
            .into_iter()
            .filter(|block| block.discrete && block.local_bytes > 0 && !block.uuid.is_empty())
            .map(|block| Device {
                index: block.index,
                uuid: block.uuid,
                name: block.name,
                backend: Backend::Vulkan,
                memory_mb: block.local_bytes / (1024 * 1024),
            })
            .collect();
        unique(devices)
    }

    fn read_line(block: &mut Block, line: &str) {
        if line.starts_with("memoryHeaps") {
            (block.in_heaps, block.heap_bytes) = (true, 0);
        } else if line.starts_with("memoryTypes") {
            block.in_heaps = false;
        } else if block.in_heaps && line.contains("MEMORY_HEAP_DEVICE_LOCAL_BIT") {
            // Taken once, even if a heap repeats the flag.
            block.local_bytes += std::mem::take(&mut block.heap_bytes);
        } else if let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            match key.trim() {
                "deviceName" => block.name = value.into(),
                "deviceUUID" => block.uuid = value.into(),
                "deviceType" => block.discrete = value.contains("DISCRETE_GPU"),
                "size" if block.in_heaps => {
                    block.heap_bytes = value
                        .split_whitespace()
                        .next()
                        .and_then(|size| size.parse().ok())
                        .unwrap_or(0);
                }
                _ => {}
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::hardware::{Pool, probe};

        const VULKAN: &str = "GPU0:\nVkPhysicalDeviceProperties:\n\tdeviceType = PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU\n\tdeviceName = AMD Radeon Graphics\n\tdeviceUUID = aa\nmemoryHeaps: count = 1\n\tmemoryHeaps[0]:\n\t\tsize = 17179869184 (0x400000000)\n\t\tflags: count = 1\n\t\t\tMEMORY_HEAP_DEVICE_LOCAL_BIT\nmemoryTypes: count = 1\nGPU1:\n\tdeviceType = PHYSICAL_DEVICE_TYPE_DISCRETE_GPU\n\tdeviceName = AMD Radeon RX 7900 XTX\n\tdeviceUUID = bb\nmemoryHeaps: count = 2\n\tmemoryHeaps[0]:\n\t\tsize = 25753026560 (0x5ff000000)\n\t\tflags: count = 1\n\t\t\tMEMORY_HEAP_DEVICE_LOCAL_BIT\n\tmemoryHeaps[1]:\n\t\tsize = 34359738368 (0x800000000)\n\t\tflags:\n\t\t\tNone\nmemoryTypes: count = 1\n";

        #[test]
        fn vulkan_reports_only_dedicated_memory_of_discrete_gpus() {
            let devices = parse_vulkan(VULKAN).unwrap();
            assert_eq!(devices.len(), 1);
            assert_eq!(
                (devices[0].name.as_str(), devices[0].memory_mb),
                ("AMD Radeon RX 7900 XTX", 24560)
            );
            assert!(parse_vulkan("").unwrap().is_empty());
        }

        #[test]
        fn an_intel_answer_is_final_even_with_only_an_integrated_gpu() {
            let arc = "1, u1, Intel Arc B580, 0000:03:00.0, 12216.5, 1.2\n0, u0, Intel UHD, 0000:00:02.0, 32000, 1.2\n";
            assert_eq!(
                parse_xpu(arc)
                    .unwrap()
                    .iter()
                    .map(|d| d.memory_mb)
                    .collect::<Vec<_>>(),
                [12217]
            );
            let run = |command: &[&str]| match command[0] {
                "xpu-smi" => Ok("0, u0, Intel UHD, 0000:00:02.0, 32000, 1.2".into()),
                "vulkaninfo" => Ok(VULKAN.into()),
                _ => bail!("missing"),
            };
            assert_eq!(
                probe("linux", "x86_64", 32768, run).unwrap().pool(),
                Pool::Cpu
            );
            assert_eq!(
                probe("windows", "x86_64", 32768, run).unwrap().vram_mb(),
                24560
            );
            assert!(parse_xpu("").is_err() && parse_xpu("0, u0, Intel").is_err());
        }
    }
}

pub mod system {
    //! Total and free system memory, read with each platform's own tools.
    use anyhow::{Context, Result, bail};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct Memory {
        pub total_mb: u64,
        pub free_mb: u64,
    }

    const WINDOWS: &[&str] = &[
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "$m = Get-CimInstance Win32_OperatingSystem; \"$($m.TotalVisibleMemorySize) $($m.FreePhysicalMemory)\"",
    ];

    /// `run` executes one command and returns its standard output.
    pub fn memory(os: &str, run: impl Fn(&[&str]) -> Result<String>) -> Result<Memory> {
        match os {
            "linux" => parse_meminfo(&std::fs::read_to_string("/proc/meminfo")?),
            "macos" => parse_mac(
                &run(&["/usr/sbin/sysctl", "-n", "hw.memsize"])?,
                &run(&["/usr/bin/vm_stat"])?,
            ),
            "windows" => parse_windows(&run(WINDOWS)?),
            _ => bail!("Local models are not supported on this system"),
        }
    }

    fn parse_meminfo(raw: &str) -> Result<Memory> {
        let field = |name: &str| {
            let line = raw
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .with_context(|| format!("Missing {name}"))?;
            let kib: u64 = line
                .split_whitespace()
                .next()
                .context("Empty memory field")?
                .parse()?;
            anyhow::Ok(kib / 1024)
        };
        Ok(Memory {
            total_mb: field("MemTotal:")?,
            free_mb: field("MemAvailable:")?,
        })
    }

    /// macOS can hand back inactive, speculative and purgeable pages at once, so they count as free.
    fn parse_mac(size: &str, stats: &str) -> Result<Memory> {
        let total: u64 = size.trim().parse().context("Invalid memory size")?;
        let page: u64 = stats
            .split_once("page size of ")
            .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok())
            .context("vm_stat reported no page size")?;
        let pages: u64 = stats
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| {
                matches!(
                    *name,
                    "Pages free" | "Pages inactive" | "Pages speculative" | "Pages purgeable"
                )
            })
            .filter_map(|(_, count)| count.trim().trim_end_matches('.').parse::<u64>().ok())
            .sum();
        Ok(Memory {
            total_mb: total / MIB,
            free_mb: (pages * page / MIB).min(total / MIB),
        })
    }

    const MIB: u64 = 1024 * 1024;

    fn parse_windows(raw: &str) -> Result<Memory> {
        let mut kib = raw
            .split_whitespace()
            .map(|value| value.parse::<u64>().context("Invalid memory size"));
        let mut next = || kib.next().context("Windows reported no memory size")?;
        Ok(Memory {
            total_mb: next()? / 1024,
            free_mb: next()? / 1024,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn each_platform_format_is_read() {
            let linux =
                parse_meminfo("MemTotal:  16384000 kB\nMemFree: 1 kB\nMemAvailable:  8192000 kB\n")
                    .unwrap();
            assert_eq!(
                linux,
                Memory {
                    total_mb: 16000,
                    free_mb: 8000
                }
            );
            let stats = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:  64.\nPages active:  999999.\nPages inactive:  128.\n";
            assert_eq!(
                parse_mac("17179869184\n", stats).unwrap(),
                Memory {
                    total_mb: 16384,
                    free_mb: 3
                }
            );
            assert_eq!(
                parse_windows("33554432 1048576\r\n").unwrap(),
                Memory {
                    total_mb: 32768,
                    free_mb: 1024
                }
            );
        }

        #[test]
        fn unreadable_memory_is_an_error() {
            assert!(parse_meminfo("MemTotal: 1 kB").is_err());
            assert!(parse_mac("17179869184", "nothing").is_err());
            assert!(parse_windows("33554432").is_err());
            assert!(memory("plan9", |_| Ok(String::new())).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_CARDS: &str = "1, GPU-b, NVIDIA GeForce RTX 3090, 24576, 00000000:02:00.0\n\
                             0, GPU-a, NVIDIA GeForce RTX 3090, 24576, 00000000:01:00.0\n";

    #[test]
    fn dedicated_cards_add_to_system_memory() {
        let hardware = probe("linux", "x86_64", 65536, |_| Ok(TWO_CARDS.into())).unwrap();
        assert_eq!(
            hardware.devices.iter().map(|d| d.index).collect::<Vec<_>>(),
            [0, 1]
        );
        assert_eq!(
            (hardware.pool(), hardware.vram_mb()),
            (Pool::Dedicated, 49152)
        );
        assert_eq!(hardware.usable_ram_mb(), 65536 - 3276);
        assert_eq!(hardware.usable_mb(), 65536 - 3276 + 49152);
    }

    #[test]
    fn shared_memory_is_counted_once() {
        let mac = probe("macos", "aarch64", 16384, |_| {
            anyhow::bail!("not installed")
        })
        .unwrap();
        assert_eq!(
            (mac.pool(), mac.vram_mb(), mac.usable_mb()),
            (Pool::Unified, 8192, 15360)
        );
        let spark = probe("linux", "aarch64", 131072, |_| {
            Ok("0, GPU-s, NVIDIA GB10, [N/A], [N/A]".into())
        })
        .unwrap();
        assert_eq!(
            (spark.pool(), spark.vram_mb(), spark.usable_mb()),
            (Pool::Unified, 131072, 131072 - 6553)
        );
    }

    #[test]
    fn amd_is_tried_on_linux_and_no_gpu_means_cpu() {
        let rocm = r#"{"card0":{"Card series":"Radeon RX 7900","Unique ID":"0x1","VRAM Total Memory (B)":"25753026560"},"system":{}}"#;
        let run = |command: &[&str]| {
            if command[0] == "rocm-smi" {
                Ok(rocm.into())
            } else {
                anyhow::bail!("missing")
            }
        };
        assert_eq!(
            probe("linux", "x86_64", 32768, run).unwrap().devices[0].memory_mb,
            24560
        );
        assert_eq!(
            probe("windows", "x86_64", 32768, run).unwrap().pool(),
            Pool::Cpu
        );
        assert!(probe("linux", "x86_64", 0, run).is_err());
    }

    #[test]
    fn malformed_or_duplicate_inventory_is_refused() {
        assert!(parse_nvidia("0, GPU-a, RTX", 1).is_err());
        assert!(parse_nvidia("0, GPU-a, RTX, lots, bus", 1).is_err());
        assert!(parse_nvidia("0, GPU-a, RTX, 8192, a\n1, GPU-a, RTX, 8192, b", 1).is_err());
        assert!(parse_rocm(r#"{"card0":{"Card series":"Radeon"}}"#).is_err());
    }
}
