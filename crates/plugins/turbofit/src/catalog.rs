//! Pinned models, best quality first. Generated from TurboFit's manifest at 75628d18.
use crate::{download::Asset, gguf::Footprint};

pub struct Model {
    pub id: &'static str,
    pub name: &'static str,
    pub weights: Asset,
    pub projector: Asset,
    /// Measured from the published file header, so a plan is possible before downloading.
    pub footprint: Footprint,
}

/// Only Qwen4's full-attention layers keep a cache: about 25.28 KiB per token at full precision.
pub const KV_BYTES_PER_TOKEN: u64 = 25_887;
pub const REPOSITORY: &str = "bartowski/Qwen4-35B-A3B-GGUF";
pub const REVISION: &str = "beca70cfdea28322e3ed11e224848936fb0ccfc6";

const PROJECTOR: Asset = Asset {
    path: "mmproj-Qwen4-35B-A3B-bf16.gguf",
    bytes: 902822112,
    sha256: "fa3362663e3f003bf4b5af85b263beab3f9ca2deb1375b4237445cba3e159b2e",
};

pub const MODELS: &[Model] = &[
    Model {
        id: "qwen4-35b-a3b-q4km",
        name: "Qwen4 35B-A3B Q4_K_M",
        weights: Asset {
            path: "Qwen4-35B-A3B-Q4_K_M.gguf",
            bytes: 37308182816,
            sha256: "e460b427a02773d2efb8f7c267460763333991ef46fb7e6db632894f7a2da3e7",
        },
        projector: PROJECTOR,
        footprint: Footprint {
            total_bytes: 38211004928,
            expert_bytes: 20086521856,
            expert_layers: 41,
        },
    },
    Model {
        id: "qwen4-35b-a3b-q3km",
        name: "Qwen4 35B-A3B Q3_K_M",
        weights: Asset {
            path: "Qwen4-35B-A3B-Q3_K_M.gguf",
            bytes: 29715747104,
            sha256: "e36621e05ecf7f35b40ed0b774fed9a0875f7862956842c3b3cb22fe2899b713",
        },
        projector: PROJECTOR,
        footprint: Footprint {
            total_bytes: 30618569216,
            expert_bytes: 15208546304,
            expert_layers: 41,
        },
    },
    Model {
        id: "qwen4-35b-a3b-iq3xxs",
        name: "Qwen4 35B-A3B IQ3_XXS",
        weights: Asset {
            path: "Qwen4-35B-A3B-IQ3_XXS.gguf",
            bytes: 27919995168,
            sha256: "acae4d8c665486f639bea9dcc43f57a889d8a9c4f1a8b8f0b82cdfb7be005739",
        },
        projector: PROJECTOR,
        footprint: Footprint {
            total_bytes: 28822817280,
            expert_bytes: 13631488000,
            expert_layers: 41,
        },
    },
    Model {
        id: "qwen4-35b-a3b-iq2xs",
        name: "Qwen4 35B-A3B IQ2_XS",
        weights: Asset {
            path: "Qwen4-35B-A3B-IQ2_XS.gguf",
            bytes: 23586042144,
            sha256: "557255ac4a25fdf2f5339a1257c7a5382f9b0f94ecd363c66c6f1b7ac2148bf2",
        },
        projector: PROJECTOR,
        footprint: Footprint {
            total_bytes: 24488864256,
            expert_bytes: 9764339712,
            expert_layers: 41,
        },
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_files_match_their_measured_sizes() {
        for model in MODELS {
            assert_eq!(
                model.weights.bytes + model.projector.bytes,
                model.footprint.total_bytes,
                "{}",
                model.id
            );
            for asset in [&model.weights, &model.projector] {
                assert!(
                    asset.sha256.len() == 64
                        && asset.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
                );
                assert!(
                    !asset.path.contains(['/', '\\']),
                    "files land directly in the model folder"
                );
            }
        }
        assert_eq!(REVISION.len(), 40);
    }
}
