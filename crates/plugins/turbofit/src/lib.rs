//! Hardware-matched local models, ported to Rust from TurboFit
//! (<https://github.com/SouthpawIN/turbofit>, MIT, see `LICENSE-TURBOFIT`).
pub mod catalog;
pub mod choose;
pub mod cli;
mod control;
pub mod download;
pub mod engine;
pub mod gguf;
pub mod hardware;
pub mod hardware_vulkan;
pub mod install;
pub mod local;
pub mod offload;
pub mod policy;
pub mod pressure;
pub mod request;
pub mod server;
pub mod system;
