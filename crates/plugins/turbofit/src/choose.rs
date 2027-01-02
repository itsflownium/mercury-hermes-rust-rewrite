//! Choose a model for this computer, plus the smaller setups to fall back to under pressure.
use crate::{
    catalog::{KV_BYTES_PER_TOKEN, MODELS, Model},
    hardware::{Hardware, Pool},
    offload::{CONTEXTS, Memory, Plan, place},
    policy::Level,
};
use anyhow::{Result, ensure};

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

/// Best setup first. Later entries need less GPU memory, and the same model is kept for as long
/// as possible: context shrinks before the model does.
pub fn ladder(hardware: &Hardware) -> Result<Vec<Rung>> {
    let memory = budget(hardware);
    let mut rungs: Vec<Rung> = Vec::new();
    let Some(best) = best(memory) else {
        anyhow::bail!(
            "None of the supported models fits this computer. The smallest needs about 27 GB of free memory"
        )
    };
    for model in MODELS.iter().skip_while(|model| model.id != best.model.id) {
        for context in CONTEXTS
            .into_iter()
            .filter(|context| *context <= best.plan.context)
        {
            let Some(plan) = place(&model.footprint, KV_BYTES_PER_TOKEN, context, memory) else {
                continue;
            };
            let smaller = rungs
                .last()
                .is_none_or(|last| load(&plan) < load(&last.plan));
            if smaller {
                rungs.push(Rung { model, plan });
            }
        }
    }
    ensure!(!rungs.is_empty(), "No setup fits this computer");
    Ok(rungs)
}

/// Running entirely on the GPU is much faster, so it beats a larger model that has to be split.
fn best(memory: Memory) -> Option<Rung> {
    let plans = || {
        MODELS.iter().filter_map(move |model| {
            let plan = CONTEXTS
                .into_iter()
                .find_map(|context| place(&model.footprint, KV_BYTES_PER_TOKEN, context, memory))?;
            Some(Rung { model, plan })
        })
    };
    plans()
        .find(|rung| rung.plan.cpu_expert_layers == 0)
        .or_else(|| plans().min_by_key(|rung| rung.plan.cpu_expert_layers))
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
        Pool::Unified => Memory::Shared {
            bytes: ram.min(hardware.vram_mb() * MIB),
        },
        Pool::Cpu => Memory::Shared { bytes: ram },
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

    #[test]
    fn a_small_computer_gets_a_clear_refusal() {
        assert!(
            ladder(&computer(16, 0))
                .err()
                .unwrap()
                .to_string()
                .contains("fits this computer")
        );
    }
}
