//! Codec registries extending Symphonia's probe and registry formats with Opus and DCA support.

pub(crate) mod dca;
mod opus;
mod raw;

use std::sync::OnceLock;

pub use self::{dca::DcaReader, opus::OpusDecoder, raw::*};
use symphonia_core::{codecs::CodecRegistry, probe::Probe};

/// Default Symphonia [`CodecRegistry`], including the (opus2-backed) Opus codec.
pub fn get_codec_registry() -> &'static CodecRegistry {
    static CODEC_REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();
    CODEC_REGISTRY.get_or_init(|| {
        let mut registry = CodecRegistry::new();
        registry.register_all::<OpusDecoder>();
        registry
    })
}

/// Default Symphonia Probe, including DCA format support.
pub fn get_probe() -> &'static Probe {
    static PROBE: OnceLock<Probe> = OnceLock::new();
    PROBE.get_or_init(|| {
        let mut probe = Probe::default();
        probe.register_all::<DcaReader>();
        probe.register_all::<RawReader>();
        probe
    })
}
