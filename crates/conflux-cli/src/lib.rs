//! Headless composition root registering compiled-in Conflux protocol providers into
//! [`conflux_core::ProtocolRegistry`].

use conflux_core::ProtocolRegistry;

/// Builds a [`ProtocolRegistry`] populated with every protocol provider enabled at compile time.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secret_query_params_and_tightens_sfb_url_detection() {
        let redacted = conflux_core::protocol::redact_url_secrets(
            "https://bbb.example.org/html5client/?sessionToken=topSecretTok&foo=bar",
        );
        assert!(!redacted.contains("topSecretTok"));
        assert!(redacted.contains("REDACTED") && redacted.contains("foo=bar"));

        let reg = default_registry();
        #[cfg(feature = "protocol-sfb")]
        {
            assert_eq!(
                reg.detect("sfb://meet.contoso.com/alice/ABCD1234")
                    .map(|p| p.protocol_id()),
                Some("sfb")
            );
            let parsed =
                conflux_sfb::MeetingUrl::parse("sfb://meet.contoso.com/alice/ABCD1234").unwrap();
            assert_eq!(parsed.host, "meet.contoso.com");
            assert_eq!(parsed.organizer, "alice");
        }
        // Arbitrary non-conferencing 2-segment URLs must NOT be misclassified as SfB
        assert!(
            reg.detect("https://docs.example.org/guide/getting-started")
                .is_none()
        );
    }
}
