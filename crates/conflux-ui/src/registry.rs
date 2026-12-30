//! Composition root for `conflux-ui`: the ONLY non-test module permitted to reference
//! individual protocol crates directly in order to register compiled-in [`MeetingProvider`]
//! implementations into [`conflux_core::ProtocolRegistry`].
//!
//! All other UI modules remain protocol-blind, driven exclusively by `conflux_core::Capabilities`,
//! `ConferenceEvent`, `MeetingCommand`, and `ConferenceMediaBridge`.

use conflux_core::ProtocolRegistry;

/// Creates a [`ProtocolRegistry`] populated with all compiled-in conferencing protocol providers.
pub fn default_registry() -> ProtocolRegistry {
    let mut reg = ProtocolRegistry::new();
    #[cfg(feature = "protocol-sfb")]
    reg.register(Box::new(conflux_sfb::SfbProvider));
    #[cfg(feature = "protocol-bbb")]
    reg.register(Box::new(conflux_bbb::BbbProvider));
    #[cfg(feature = "protocol-livekit")]
    reg.register(Box::new(conflux_livekit::LiveKitProvider));
    #[cfg(feature = "protocol-cms")]
    reg.register(Box::new(conflux_cms::CmsProvider));
    #[cfg(feature = "protocol-jitsi")]
    reg.register(Box::new(conflux_jitsi::JitsiProvider));
    #[cfg(feature = "protocol-matrix")]
    reg.register(Box::new(conflux_matrix::MatrixProvider));
    reg
}
