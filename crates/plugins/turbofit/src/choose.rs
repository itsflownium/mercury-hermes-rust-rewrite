//! Choose a model for this computer, plus the smaller setups to fall back to under pressure.
use crate::{
    catalog::{MODELS, Model},
    hardware::{Backend, Device, Hardware, Pool},
    offload::{CONTEXTS, Memory, Plan, RAM_RESERVE, VRAM_RESERVE, place},
    policy::Level,
};
use anyhow::{Result, bail};

const MIB: u64 = 1024 * 1024;

#[derive(Clone)]
pub struct Rung {
    pub model: &'static Model,
    pub plan: Plan,
    /// Bytes on each card, in `cards` order, when one card is not enough. Empty for a single card.
    pub split: Vec<u64>,
}

impl Rung {
    /// What the yield policy needs to know. A shared pool is treated as one card.
    pub fn level(&self, pool: Pool, cards: usize) -> Level {
        let (vram, ram) = (
            self.plan.vram_bytes.div_ceil(MIB),
            self.plan.ram_bytes.div_ceil(MIB),
        );
        if pool != Pool::Dedicated {
            return Level {
                vram_mb: vec![ram],
                ram_mb: 0,
            };
        }
        let mut vram_mb: Vec<_> = self.split.iter().map(|bytes| bytes.div_ceil(MIB)).collect();
        if vram_mb.is_empty() {
            // A single-card setup uses the largest card, which comes first.
            vram_mb.push(vram);
        }
        vram_mb.resize(cards.max(1), 0);
        Level {
            vram_mb,
            ram_mb: ram,
        }
    }
}

/// The cards a model may use, largest first. Only NVIDIA cards are combined, because only their
/// IDs tell llama.cpp exactly which cards to use.
pub fn cards(hardware: &Hardware) -> Vec<Device> {
    if hardware.pool() != Pool::Dedicated {
        return Vec::new();
    }
    let mut cards = hardware.devices.clone();
    cards.sort_by_key(|card| std::cmp::Reverse(card.memory_mb));
    if cards.iter().any(|card| card.backend != Backend::Cuda) {
        cards.truncate(1);
    }
    cards
}

/// Best setup first. Later entries need less memory, and the same model is kept for as long as
/// possible: context shrinks before the model does.
pub fn ladder(hardware: &Hardware) -> Result<Vec<Rung>> {
    let memory = budget(hardware);
    let cards: Vec<_> = cards(hardware)
        .iter()
        .map(|card| card.memory_mb * MIB)
        .collect();
    let Some(best) = best(memory, &cards) else {
        bail!(too_small())
    };
    let mut rungs: Vec<Rung> = Vec::new();
    for model in MODELS.iter().skip_while(|model| model.id != best.model.id) {
        for rung in
            setups(model, memory, &cards).filter(|rung| rung.plan.context <= best.plan.context)
        {
            if rungs
                .last()
                .is_none_or(|last| load(&rung.plan) < load(&last.plan))
            {
                rungs.push(rung);
            }
        }
    }
    Ok(rungs)
}

/// Every context size that fits, largest first. One card is preferred, then several cards, and
/// system memory is used only when the cards together are too small.
fn setups(model: &'static Model, memory: Memory, cards: &[u64]) -> impl Iterator<Item = Rung> {
    CONTEXTS
        .into_iter()
        .filter(|context| *context <= model.max_context)
        .filter_map(move |context| {
            let one = place(&model.footprint, model.kv_bytes_per_token, context, memory);
            let (plan, split) = match one {
                Some(plan) if plan.cpu_expert_layers == 0 => (plan, Vec::new()),
                one => across(model, context, cards).or(one.map(|plan| (plan, Vec::new())))?,
            };
            Some(Rung { model, plan, split })
        })
}

/// Share a whole model between cards in proportion to their usable memory. Cards hold whole
/// layers, so each keeps room for one more layer than its share.
fn across(model: &Model, context: u32, cards: &[u64]) -> Option<(Plan, Vec<u64>)> {
    if cards.len() < 2 {
        return None;
    }
    let total = model.footprint.total_bytes + model.kv_bytes_per_token * u64::from(context);
    let layer = total / u64::from(model.footprint.expert_layers.max(1));
    let usable: Vec<_> = cards
        .iter()
        .map(|card| card.saturating_sub(VRAM_RESERVE + layer))
        .collect();
    let room: u64 = usable.iter().sum();
    if total > room {
        return None;
    }
    let share = |card: &u64| (u128::from(total) * u128::from(*card) / u128::from(room)) as u64;
    let plan = Plan {
        context,
        cpu_expert_layers: 0,
        vram_bytes: total,
        ram_bytes: 0,
    };
    Some((plan, usable.iter().map(share).collect()))
}

/// Within one model family, running entirely on the GPU beats a larger file that has to be split.
/// The smaller family is only for computers that cannot run the better one at all.
fn best(memory: Memory, cards: &[u64]) -> Option<Rung> {
    MODELS
        .chunk_by(|a, b| a.repository == b.repository)
        .find_map(|family| {
            let fits = || {
                family
                    .iter()
                    .filter_map(|model| setups(model, memory, cards).next())
            };
            fits()
                .find(|rung| rung.plan.cpu_expert_layers == 0)
                .or_else(|| fits().min_by_key(|rung| rung.plan.cpu_expert_layers))
        })
}

fn too_small() -> String {
    let floor = CONTEXTS.into_iter().min().unwrap_or_default();
    let needed = MODELS
        .iter()
        .map(|model| model.footprint.total_bytes + model.kv_bytes_per_token * u64::from(floor))
        .min()
        .unwrap_or_default();
    format!(
        "This computer has too little memory. The smallest model needs about {} GB for itself",
        needed.div_ceil(1_000_000_000)
    )
}

/// The memory a yield has to free: the GPU's, or the shared pool's.
fn load(plan: &Plan) -> u64 {
    if plan.vram_bytes > 0 {
        plan.vram_bytes
    } else {
        plan.ram_bytes
    }
}

/// What one card can hold. `across` handles several.
fn budget(hardware: &Hardware) -> Memory {
    let ram = hardware.usable_ram_mb() * MIB;
    match hardware.pool() {
        Pool::Dedicated => {
            let largest = hardware
                .devices
                .iter()
                .map(|device| device.memory_mb)
                .max()
                .unwrap_or(0);
            Memory::Dedicated {
                vram: largest * MIB,
                ram,
            }
        }
        // The size reported for Apple silicon already leaves 8 GB for the system.
        Pool::Unified
            if hardware
                .devices
                .iter()
                .all(|device| device.backend == Backend::Metal) =>
        {
            Memory::Shared {
                bytes: hardware.vram_mb() * MIB,
            }
        }
        Pool::Unified => Memory::Shared {
            bytes: ram
                .min(hardware.vram_mb() * MIB)
                .saturating_sub(RAM_RESERVE),
        },
        Pool::Cpu => Memory::Shared {
            bytes: ram.saturating_sub(RAM_RESERVE),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn computer(ram_gb: u64, card_gb: u64) -> Hardware {
        let device = Device {
            index: 0,
            uuid: "a".into(),
            name: "Card".into(),
            backend: Backend::Cuda,
            memory_mb: card_gb * 1024,
        };
        Hardware {
            ram_mb: ram_gb * 1024,
            devices: if card_gb == 0 { vec![] } else { vec![device] },
        }
    }

    #[test]
    fn a_model_that_fits_the_gpu_beats_a_larger_split_one() {
        let rungs = ladder(&computer(128, 32)).unwrap();
        assert_eq!(rungs[0].plan.cpu_expert_layers, 0);
        assert_ne!(rungs[0].model.id, MODELS[0].id);
        let big = ladder(&computer(128, 96)).unwrap();
        assert_eq!(
            (big[0].model.id, big[0].plan.context),
            (MODELS[0].id, 1_048_576)
        );
    }

    #[test]
    fn a_24_gb_card_keeps_some_experts_in_system_memory() {
        let rungs = ladder(&computer(64, 24)).unwrap();
        assert!(rungs[0].plan.cpu_expert_layers > 0 && rungs[0].plan.ram_bytes > 0);
    }

    #[test]
    fn every_step_down_frees_memory_and_keeps_at_least_64k() {
        for hardware in [
            computer(64, 24),
            computer(128, 32),
            computer(128, 96),
            computer(64, 0),
        ] {
            let rungs = ladder(&hardware).unwrap();
            assert!(
                rungs
                    .windows(2)
                    .all(|pair| load(&pair[1].plan) < load(&pair[0].plan))
            );
            assert!(rungs.iter().all(|rung| rung.plan.context >= 65_536));
        }
    }

    fn mac(ram_gb: u64) -> Hardware {
        let mut mac = computer(ram_gb, ram_gb - 8);
        (mac.devices[0].backend, mac.devices[0].uuid) =
            (Backend::Metal, "apple-unified-memory".into());
        mac.devices[0].name = "Apple Silicon Unified Memory".into();
        mac
    }

    #[test]
    fn a_16_gb_mac_and_an_8_gb_card_get_the_small_model() {
        for hardware in [mac(16), computer(16, 8), computer(64, 8), computer(16, 0)] {
            let rungs = ladder(&hardware).unwrap();
            assert!(
                rungs
                    .iter()
                    .all(|rung| rung.model.id == "maple-preview-tq2")
            );
            assert_eq!(rungs[0].plan.context, 131_072);
        }
    }

    #[test]
    fn larger_computers_keep_the_small_model_as_the_last_fallback() {
        for hardware in [mac(64), computer(64, 24), computer(128, 32)] {
            let rungs = ladder(&hardware).unwrap();
            assert!(
                rungs[0].model.id.starts_with("qwen4")
                    && rungs.last().unwrap().model.id.starts_with("maple")
            );
        }
    }

    #[test]
    fn a_very_small_computer_gets_a_clear_refusal() {
        let error = ladder(&computer(8, 0)).err().unwrap().to_string();
        assert!(
            error.contains("too little memory") && error.contains("7 GB"),
            "{error}"
        );
    }

    fn several(ram_gb: u64, sizes: &[u64], backend: Backend) -> Hardware {
        let mut hardware = computer(ram_gb, 1);
        let card = hardware.devices[0].clone();
        hardware.devices = sizes
            .iter()
            .enumerate()
            .map(|(at, gb)| Device {
                index: at as u32,
                uuid: format!("GPU-{at}"),
                memory_mb: gb * 1024,
                backend,
                ..card.clone()
            })
            .collect();
        hardware
    }

    #[test]
    fn two_nvidia_cards_share_a_model_that_one_cannot_hold() {
        let hardware = several(64, &[16, 24], Backend::Cuda);
        let best = ladder(&hardware).unwrap().remove(0);
        assert_eq!((best.plan.cpu_expert_layers, best.split.len()), (0, 2));
        assert!(best.split.iter().sum::<u64>() <= best.plan.vram_bytes);
        assert!(
            best.split[0] > best.split[1],
            "the larger card comes first and holds more"
        );
        for (bytes, card) in best.split.iter().zip(cards(&hardware)) {
            assert!(*bytes < card.memory_mb * MIB - VRAM_RESERVE);
        }
        let level = best.level(Pool::Dedicated, 2);
        assert_eq!(level.vram_mb.len(), 2);
    }

    #[test]
    fn one_card_is_used_when_it_is_enough_or_cards_cannot_be_combined() {
        let enough = ladder(&several(64, &[96, 96], Backend::Cuda)).unwrap();
        assert!(enough[0].split.is_empty());
        assert_eq!(enough[0].level(Pool::Dedicated, 2).vram_mb[1], 0);
        let amd = several(64, &[24, 24], Backend::Vulkan);
        assert_eq!(cards(&amd).len(), 1);
        assert!(
            ladder(&amd)
                .unwrap()
                .iter()
                .all(|rung| rung.split.is_empty())
        );
        assert!(cards(&mac(16)).is_empty());
    }
}
