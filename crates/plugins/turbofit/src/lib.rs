//! Hardware-matched local models, ported to Rust from TurboFit
//! (<https://github.com/SouthpawIN/turbofit>, MIT, see `LICENSE-TURBOFIT`).
pub mod choose;
pub mod engine;
pub mod hardware;
pub mod install;
pub mod local;
pub mod policy;
pub mod server;
pub use choose::{catalog, offload};
pub use engine::gguf;
pub use hardware::{system, vulkan as hardware_vulkan};
pub use install::download;
pub use local::cli;
pub use policy::pressure;
pub use server::request;
pub(crate) use local::control;
