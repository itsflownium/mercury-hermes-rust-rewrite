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
