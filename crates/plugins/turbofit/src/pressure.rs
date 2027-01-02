//! Measure who is using each GPU. Other programs are only ever read, never signalled.
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeSet;

pub const CARD_QUERY: &[&str] = &[
    "nvidia-smi",
    "--query-gpu=index,uuid,memory.total,memory.used",
    "--format=csv,noheader,nounits",
];
pub const PROCESS_QUERY: &[&str] = &[
    "nvidia-smi",
    "--query-compute-apps=gpu_uuid,pid,used_gpu_memory,process_name",
    "--format=csv,noheader,nounits",
];
const DESKTOP_MB: u64 = 256;
const SAFETY_MB: u64 = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub index: u32,
    pub uuid: String,
    pub total_mb: u64,
    pub used_mb: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub gpu_uuid: String,
    pub pid: u32,
    pub used_mb: u64,
    pub desktop: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardPressure {
    /// Memory our model could use, including what it already holds.
    pub available_mb: u64,
    /// Another program is doing real GPU work on this card.
    pub contended: bool,
}

/// `ours` are processes Mercury started. `processes` is `None` when the driver cannot list them.
pub fn measure(
    cards: &[Card],
    processes: Option<&[Process]>,
    ours: &BTreeSet<u32>,
    contention_mb: u64,
) -> Vec<CardPressure> {
    cards
        .iter()
        .map(|card| measure_card(card, processes.unwrap_or_default(), ours, contention_mb))
        .collect()
}

fn measure_card(
    card: &Card,
    processes: &[Process],
    ours: &BTreeSet<u32>,
    contention_mb: u64,
) -> CardPressure {
    let (mut managed, mut desktop, mut external, mut contended) = (0, 0, 0, false);
    for process in processes
        .iter()
        .filter(|process| process.gpu_uuid == card.uuid)
    {
        if ours.contains(&process.pid) {
            managed += process.used_mb;
        } else if process.desktop {
            desktop += process.used_mb;
        } else {
            external += process.used_mb;
            contended |= process.used_mb >= contention_mb;
        }
    }
    let desktop = desktop.max(DESKTOP_MB);
    // Memory nobody claims still is not ours to use.
    let unexplained = card.used_mb.saturating_sub(managed + desktop + external);
    let taken = desktop + external + unexplained + SAFETY_MB;
    CardPressure {
        available_mb: card.total_mb.saturating_sub(taken),
        contended,
    }
}

pub fn parse_cards(raw: &str) -> Result<Vec<Card>> {
    let mut cards = Vec::new();
    for line in raw.lines().filter(|line| !line.trim().is_empty()) {
        let fields: Vec<_> = line.split(',').map(str::trim).collect();
        let [index, uuid, total, used] = fields[..] else {
            bail!("Unexpected nvidia-smi memory row")
        };
        cards.push(Card {
            index: index.parse().context("Invalid GPU index")?,
            uuid: uuid.into(),
            total_mb: total.parse().context("Invalid GPU memory size")?,
            used_mb: used.parse().context("Invalid GPU memory use")?,
        });
    }
    ensure!(!cards.is_empty(), "nvidia-smi listed no GPUs");
    Ok(cards)
}

pub fn parse_processes(raw: &str) -> Result<Vec<Process>> {
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let fields: Vec<_> = line.splitn(4, ',').map(str::trim).collect();
            let [uuid, pid, used, name] = fields[..] else {
                bail!("Unexpected nvidia-smi process row")
            };
            let name = name.to_ascii_lowercase();
            Ok(Process {
                gpu_uuid: uuid.into(),
                pid: pid.parse().context("Invalid GPU process ID")?,
                used_mb: used.parse().context("Invalid GPU process memory")?,
                desktop: ["xorg", "wayland", "gnome-shell", "kwin"]
                    .iter()
                    .any(|part| name.contains(part)),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressure(used: u64, processes: &str) -> CardPressure {
        let cards = parse_cards(&format!("0, GPU-a, 24576, {used}")).unwrap();
        measure(
            &cards,
            Some(&parse_processes(processes).unwrap()),
            &BTreeSet::from([10]),
            1024,
        )[0]
    }

    #[test]
    fn our_own_model_does_not_count_as_pressure() {
        let own = pressure(20256, "GPU-a, 10, 20000, llama-server");
        assert_eq!(
            own,
            CardPressure {
                available_mb: 24576 - 256 - 512,
                contended: false
            }
        );
    }

    #[test]
    fn another_program_reduces_memory_and_marks_the_card() {
        let game = pressure(
            28256,
            "GPU-a, 10, 20000, llama-server\nGPU-a, 99, 8000, /games/a, b.exe",
        );
        assert_eq!(
            game,
            CardPressure {
                available_mb: 24576 - 256 - 8000 - 512,
                contended: true
            }
        );
        assert!(!pressure(800, "GPU-a, 99, 500, browser").contended);
        assert!(!pressure(3000, "GPU-a, 99, 3000, /usr/lib/Xorg").contended);
        assert!(!pressure(300, "GPU-other, 99, 9000, game").contended);
    }

    #[test]
    fn unexplained_memory_is_not_offered() {
        let cards = parse_cards("0, GPU-a, 24576, 4256").unwrap();
        let unknown = measure(&cards, None, &BTreeSet::new(), 1024)[0];
        assert_eq!(
            unknown,
            CardPressure {
                available_mb: 24576 - 4256 - 512,
                contended: false
            }
        );
    }

    #[test]
    fn malformed_rows_are_errors() {
        assert!(parse_cards("").is_err());
        assert!(parse_cards("0, GPU-a, 24576").is_err());
        assert!(parse_processes("GPU-a, x, 1, name").is_err());
        assert!(parse_processes("").unwrap().is_empty());
    }
}
