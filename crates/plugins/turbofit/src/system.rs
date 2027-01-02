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
