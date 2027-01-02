# TurboFit in Rust

A Rust port of [TurboFit](https://github.com/SouthpawIN/turbofit) at `75628d18`, used under the [MIT license](LICENSE-TURBOFIT).
It chooses a local model that fits the computer, runs it and gives the GPU back when another program needs it.

**This port is unfinished and is not connected to Mercury yet.**

## Port status

Every module in `src/turbofit_runtime` is listed.

| Module | Status | Notes |
| --- | --- | --- |
| `context_floor` | ported, unit tested |  |
| `downloads` | ported, unit tested |  |
| `experts` | ported, unit tested | one GPU; the multi-GPU split is still to port |
| `gguf_footprint` | ported, unit tested |  |
| `gpu` | ported, unit tested | NVIDIA only so far |
| `hardware` | ported, unit tested | NVIDIA, AMD, Intel, Apple and Vulkan; no one-hour cache yet |
| `intel_xpu` | ported, unit tested | inventory only; per-process use still to port |
| `managed_engine` | ported, unit tested | llama.cpp start and stop only |
| `native_backend` | ported, unit tested | llama.cpp start and stop only |
| `offload` | ported, unit tested |  |
| `policy` | ported, unit tested | grows one level at a time; direct growth still to port |
| `pressure` | ported, unit tested |  |
| `pressure_probe` | ported, unit tested | NVIDIA only so far |
| `allowed_lineup` | to port |  |
| `apple_mlx` | to port | MLX itself is Python |
| `artifacts` | to port |  |
| `chain` | to port |  |
| `controller` | to port |  |
| `cpu_features` | to port |  |
| `doctor` | to port |  |
| `engine_check` | to port |  |
| `fit_check` | to port |  |
| `fit_ladders` | to port |  |
| `fit_view` | to port |  |
| `gateway_runtime` | to port |  |
| `gguf_remote` | to port |  |
| `hybrid_runtime` | to port |  |
| `local_inventory` | to port |  |
| `manual_profiles` | to port |  |
| `maple_swa` | to port |  |
| `migration` | to port | import of existing TurboFit settings |
| `model_catalog` | to port |  |
| `native_lifecycle` | to port |  |
| `onboard` | to port |  |
| `placement` | to port |  |
| `predicted_turbofit_list` | to port |  |
| `profile_io` | to port |  |
| `quant_policy` | to port |  |
| `recipes` | to port |  |
| `recommend` | to port |  |
| `reconciler` | to port |  |
| `registry` | to port |  |
| `request_normalisation` | to port |  |
| `routes` | to port |  |
| `runtime_backends` | to port |  |
| `runtime_cli` | to port |  |
| `runtime_profile` | to port |  |
| `runtime_service` | to port |  |
| `schema` | to port |  |
| `selection` | to port |  |
| `tailnet` | to port |  |
| `tier_fit` | to port |  |
| `turbofit_list` | to port |  |
| `animatediff_worker` | external engine | runs a model inside Python, so it cannot be Rust |
| `freetoken` | external engine | launch support to port; users install the engine |
| `media_pipeline` | external engine | launch support to port; users install the engine |
| `multimodal` | external engine | launch support to port; users install the engine |
| `strata` | external engine | launch support to port; users install the engine |
| `strata_planner` | external engine | launch support to port; users install the engine |
| `strata_tiers` | external engine | launch support to port; users install the engine |
| `hermes_bridge` | Mercury already has this | links into the Python Hermes app, replaced by this crate |
| `hermes_fit` | Mercury already has this | links into the Python Hermes app, replaced by this crate |
| `agentic_pair_benchmark` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `artifact_gate` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `backend` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `benchmark_schema` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `benchmark_stage` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `campaign` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `catalog_campaign` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `discovery_queue` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `evidence` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `executor` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `hermes_index` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `hermes_suites` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `intel_leaderboard` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `intelligence` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `intelligence_campaign` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `intelligence_readme` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `leaderboard` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `list_promotion` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `model_intel` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `offload_gate` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `pier_agent` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `pier_limits` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `runtime_gate` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `salt_qualification` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `tier_report` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `tier_tournament` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `wiki` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
