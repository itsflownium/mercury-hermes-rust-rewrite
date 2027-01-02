# TurboFit in Rust

A Rust port of [TurboFit](https://github.com/SouthpawIN/turbofit) at `75628d18`, used under the [MIT license](LICENSE-TURBOFIT).
It chooses a local model that fits the computer, runs it and gives the GPU back when another program needs it.

**This port is unfinished.** Its tests use made-up hardware and a stand-in model.

One real trial has been run, with Maple Preview on a 16 GB Apple M4. It loaded in 28 seconds, streamed three short replies at 45 to 115 tokens a second and called tools from a Mercury chat. macOS moved about 2.5 GB to swap meanwhile. Nothing has been run on Windows, Linux, an NVIDIA, AMD or Intel GPU, or with a Qwen4 model.

## Use it

In the desktop app, open **Settings → Custom Endpoints** and choose **Check this computer**. Mercury shows a model that fits and its size. **Download** fetches it, **Start** runs it and **Use in chats** makes it the provider for your chats. Pausing keeps what arrived. Closing Mercury stops the model.

From a terminal:

`DIR` is any folder with room for the model.

1. `mercury-cli gateway turbofit scan` lists the setups that fit this computer, best first.
2. `mercury-cli gateway turbofit setup DIR` shows the recommended model and its download size. Add `--download` to fetch it and the pinned llama.cpp release.
3. `mercury-cli gateway turbofit serve DIR` runs the model at `http://127.0.0.1:8091/v1` until you stop it.
4. In Mercury, choose the TurboFit preset and the `auto` model.

`serve` unloads the model or moves to a smaller setup when memory runs short, and brings it back after two minutes of free memory. Only programs on this computer can connect.

| Limit | Effect |
| --- | --- |
| AMD and Intel GPUs | Only the largest card is used. Other programs are noticed from total memory use, except on Linux with Intel's `xpu-smi`, which lists them |
| Several NVIDIA GPUs | A model is split between cards only when it then fits without system memory |
| Intel Macs and Windows on ARM with a GPU | No ready-made llama.cpp build is pinned |
| Maple Preview, the small-computer model | Text only |

## Port status

Every module in `src/turbofit_runtime` is listed.

| Module | Status | Notes |
| --- | --- | --- |
| `chain` | ported, unit tested | fallback order is built from measured sizes; a user's own chain is still to port |
| `context_floor` | ported, unit tested |  |
| `controller` | ported, unit tested | keeps no saved state between runs |
| `downloads` | ported, unit tested |  |
| `experts` | ported, unit tested | several NVIDIA cards share a model in proportion to their memory |
| `fit_check` | ported, unit tested |  |
| `gateway_runtime` | ported, unit tested |  |
| `gguf_footprint` | ported, unit tested |  |
| `gguf_remote` | ported, unit tested | sizes are pinned instead of read from the network |
| `gpu` | ported, unit tested | NVIDIA, AMD and Intel; tested with sample output only |
| `hardware` | ported, unit tested | NVIDIA, AMD, Intel, Apple and Vulkan; no one-hour cache yet |
| `intel_xpu` | ported, unit tested | inventory, memory and processes |
| `managed_engine` | ported, unit tested | llama.cpp start and stop only |
| `maple_swa` | ported, unit tested | the published file carries the pattern, so nothing is derived |
| `native_backend` | ported, unit tested | llama.cpp start and stop only |
| `offload` | ported, unit tested |  |
| `onboard` | ported, unit tested | one recommendation and its download; no fallback download yet |
| `policy` | ported, unit tested | grows one level at a time; direct growth still to port |
| `pressure_probe` | ported, unit tested | NVIDIA, AMD and Intel; tested with sample output only |
| `pressure` | ported, unit tested |  |
| `reconciler` | ported, unit tested |  |
| `request_normalisation` | ported, unit tested | reasoning budgets still to port |
| `allowed_lineup` | to port |  |
| `apple_mlx` | to port | MLX itself is Python |
| `artifacts` | to port |  |
| `cpu_features` | to port |  |
| `doctor` | to port |  |
| `engine_check` | to port |  |
| `fit_ladders` | to port |  |
| `fit_view` | to port |  |
| `hybrid_runtime` | to port |  |
| `local_inventory` | to port |  |
| `manual_profiles` | to port |  |
| `migration` | to port | import of existing TurboFit settings |
| `model_catalog` | to port |  |
| `native_lifecycle` | to port |  |
| `placement` | to port |  |
| `predicted_turbofit_list` | to port |  |
| `profile_io` | to port |  |
| `quant_policy` | to port |  |
| `recipes` | to port |  |
| `recommend` | to port |  |
| `registry` | to port |  |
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
| `strata_planner` | external engine | launch support to port; users install the engine |
| `strata_tiers` | external engine | launch support to port; users install the engine |
| `strata` | external engine | launch support to port; users install the engine |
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
| `intelligence_campaign` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `intelligence_readme` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
| `intelligence` | maintainer tool | benchmarks models and writes TurboFit's published tables; to port after the user features |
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
