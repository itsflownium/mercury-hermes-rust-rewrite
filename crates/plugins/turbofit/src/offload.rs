//! Decide how much of a model fits on the GPU and how large its context can be.
use crate::gguf::Footprint;
use anyhow::{Result, ensure};

const MIB: u64 = 1024 * 1024;
pub const VRAM_RESERVE: u64 = 1536 * MIB;
pub const RAM_RESERVE: u64 = 2048 * MIB;
/// Context sizes to try, largest first. Nothing below 64K is offered.
pub const CONTEXTS: [u32; 4] = [1_048_576, 262_144, 131_072, 65_536];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Memory {
    /// Separate GPU memory, with system memory available for experts.
    Dedicated { vram: u64, ram: u64 },
    /// One pool for everything: a shared-memory GPU or no GPU.
    Shared { bytes: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub context: u32,
    /// llama.cpp's `--n-cpu-moe`: expert layers kept in system memory.
    pub cpu_expert_layers: u32,
    pub vram_bytes: u64,
    pub ram_bytes: u64,
}

/// The largest context this memory can hold, or an error when even 64K does not fit.
pub fn plan(model: &Footprint, kv_bytes_per_token: u64, memory: Memory) -> Result<Plan> {
    let best = CONTEXTS
        .iter()
        .find_map(|context| place(model, kv_bytes_per_token, *context, memory));
    ensure!(
        best.is_some(),
        "This model needs more memory than this computer has free"
    );
    Ok(best.expect("checked above"))
}

/// Place the model at one context size, or `None` when it does not fit.
pub fn place(
    model: &Footprint,
    kv_bytes_per_token: u64,
    context: u32,
    memory: Memory,
) -> Option<Plan> {
    let kv = kv_bytes_per_token.checked_mul(u64::from(context))?;
    let total = model.total_bytes.checked_add(kv)?;
    let (vram, ram) = match memory {
        Memory::Shared { bytes } => {
            let fits = total <= bytes.saturating_sub(RAM_RESERVE);
            return fits.then_some(Plan {
                context,
                cpu_expert_layers: 0,
                vram_bytes: 0,
                ram_bytes: total,
            });
        }
        Memory::Dedicated { vram, ram } => (
            vram.saturating_sub(VRAM_RESERVE),
            ram.saturating_sub(RAM_RESERVE),
        ),
    };
    if total <= vram {
        return Some(Plan {
            context,
            cpu_expert_layers: 0,
            vram_bytes: total,
            ram_bytes: 0,
        });
    }
    if model.expert_layers == 0 {
        return None;
    }
    // Everything except the experts has to stay on the GPU.
    let fixed = total.checked_sub(model.expert_bytes)?;
    let per_layer = model
        .expert_bytes
        .div_ceil(u64::from(model.expert_layers))
        .max(1);
    let on_gpu = u32::try_from(vram.checked_sub(fixed)? / per_layer).unwrap_or(u32::MAX);
    let moved = model.expert_layers.saturating_sub(on_gpu);
    let ram_bytes = u64::from(moved) * per_layer;
    (ram_bytes <= ram).then_some(Plan {
        context,
        cpu_expert_layers: moved,
        vram_bytes: fixed + u64::from(model.expert_layers - moved) * per_layer,
        ram_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * MIB;
    /// 4 GiB that must stay on the GPU and 16 GiB of experts in 16 layers.
    fn moe() -> Footprint {
        Footprint {
            total_bytes: 20 * GIB,
            expert_bytes: 16 * GIB,
            expert_layers: 16,
        }
    }

    #[test]
    fn a_large_card_holds_everything() {
        let memory = Memory::Dedicated {
            vram: 24 * GIB,
            ram: 0,
        };
        let plan = plan(&moe(), 0, memory).unwrap();
        assert_eq!(
            (plan.cpu_expert_layers, plan.vram_bytes, plan.ram_bytes),
            (0, 20 * GIB, 0)
        );
    }

    #[test]
    fn a_small_card_moves_only_as_many_expert_layers_as_needed() {
        let memory = Memory::Dedicated {
            vram: 12 * GIB + VRAM_RESERVE,
            ram: 8 * GIB + RAM_RESERVE,
        };
        let plan = plan(&moe(), 0, memory).unwrap();
        assert_eq!(
            (plan.cpu_expert_layers, plan.vram_bytes, plan.ram_bytes),
            (8, 12 * GIB, 8 * GIB)
        );
        let less = Memory::Dedicated {
            vram: 12 * GIB + VRAM_RESERVE,
            ram: 8 * GIB + RAM_RESERVE - 1,
        };
        assert!(super::plan(&moe(), 0, less).is_err());
    }

    #[test]
    fn context_shrinks_to_fit_but_never_below_64k() {
        let kv = 64 * 1024; // 4 GiB at 64K, 8 GiB at 128K, 16 GiB at 256K
        let shared = |gib: u64| {
            plan(
                &moe(),
                kv,
                Memory::Shared {
                    bytes: gib * GIB + RAM_RESERVE,
                },
            )
        };
        assert_eq!(shared(36).unwrap().context, 262_144);
        assert_eq!(shared(28).unwrap().context, 131_072);
        assert_eq!(shared(24).unwrap().context, 65_536);
        assert!(shared(23).is_err());
    }

    #[test]
    fn a_dense_model_is_not_split() {
        let dense = Footprint {
            total_bytes: 20 * GIB,
            expert_bytes: 0,
            expert_layers: 0,
        };
        assert!(
            plan(
                &dense,
                0,
                Memory::Dedicated {
                    vram: 12 * GIB,
                    ram: 64 * GIB
                }
            )
            .is_err()
        );
    }
}
