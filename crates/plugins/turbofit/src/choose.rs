//! Choose a model for this computer, plus the smaller setups to fall back to under pressure.
use crate::{
    catalog::{MODELS, Model},
    hardware::{Backend, Hardware, Pool},
    offload::{CONTEXTS, Memory, Plan, RAM_RESERVE, place},
    policy::Level,
};
use anyhow::{Result, bail};

const MIB: u64 = 1024 * 1024;

#[derive(Clone, Copy)]
pub struct Rung {
    pub model: &'static Model,
    pub plan: Plan,
}

impl Rung {
    /// What the yield policy needs to know. A shared pool is treated as one card.
    pub fn level(&self, pool: Pool) -> Level {
        let (vram, ram) = (
            self.plan.vram_bytes.div_ceil(MIB),
            self.plan.ram_bytes.div_ceil(MIB),
        );
        match pool {
            Pool::Dedicated => Level {
                vram_mb: vec![vram],
                ram_mb: ram,
            },
            Pool::Unified | Pool::Cpu => Level {
                vram_mb: vec![ram],
                ram_mb: 0,
            },
        }
    }
}

/// Best setup first. Later entries need less memory, and the same model is kept for as long as
/// possible: context shrinks before the model does.
pub fn ladder(hardware: &Hardware) -> Result<Vec<Rung>> {
    let memory = budget(hardware);
    let Some(best) = best(memory) else {
        bail!(too_small())
    };
    let mut rungs: Vec<Rung> = Vec::new();
    for model in MODELS.iter().skip_while(|model| model.id != best.model.id) {
        for plan in plans(model, memory).filter(|plan| plan.context <= best.plan.context) {
            if rungs
                .last()
                .is_none_or(|last| load(&plan) < load(&last.plan))
            {
                rungs.push(Rung { model, plan });
            }
        }
    }
    Ok(rungs)
}

/// Every context size that fits, largest first.
fn plans(model: &'static Model, memory: Memory) -> impl Iterator<Item = Plan> {
    CONTEXTS
        .into_iter()
        .filter(|context| *context <= model.max_context)
        .filter_map(move |context| {
            place(&model.footprint, model.kv_bytes_per_token, context, memory)
        })
}

/// Within one model family, running entirely on the GPU beats a larger file that has to be split.
/// The smaller family is only for computers that cannot run the better one at all.
fn best(memory: Memory) -> Option<Rung> {
    MODELS
        .chunk_by(|a, b| a.repository == b.repository)
        .find_map(|family| {
            let fits = || {
                family.iter().filter_map(move |model| {
                    Some(Rung {
                        model,
                        plan: plans(model, memory).next()?,
                    })
                })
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

/// Splitting one model across several GPUs is not supported yet, so the largest card decides.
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
    use crate::hardware::{Backend, Device};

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
}
