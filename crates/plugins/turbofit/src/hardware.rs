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
