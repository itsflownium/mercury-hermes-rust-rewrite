//! Hardware-matched local models, ported to Rust from TurboFit
//! (<https://github.com/SouthpawIN/turbofit>, MIT, see `LICENSE-TURBOFIT`).
pub mod catalog;
pub mod download;
pub mod engine;
pub mod gguf;
pub mod hardware;
pub mod hardware_vulkan;
pub mod offload;
pub mod policy;
pub mod pressure;
