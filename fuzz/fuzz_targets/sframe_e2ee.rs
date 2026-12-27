#![no_main]

use conflux_media::e2ee::{E2eeMediaCodec, FrameCryptor};
use libfuzzer_sys::fuzz_target;
use std::sync::OnceLock;

static CRYPTOR: OnceLock<conflux_media::e2ee::SharedFrameCryptor> = OnceLock::new();

fuzz_target!(|data: &[u8]| {
    if data.is_empty() {
        return;
    }
    let cryptor =
        CRYPTOR.get_or_init(|| FrameCryptor::from_passphrase("conflux-fuzz-key", b"conflux-salt"));
    let codec = match data[0] % 5 {
        0 => E2eeMediaCodec::Opus,
        1 => E2eeMediaCodec::Vp8,
        2 => E2eeMediaCodec::H264,
        3 => E2eeMediaCodec::Vp9,
        _ => E2eeMediaCodec::Av1,
    };
    let payload = &data[1..];
    // 1. Untrusted inbound frame decryption must never panic or OOM on arbitrary bytes.
    let _ = cryptor.decrypt_frame(codec, payload);
    // 2. Roundtrip encrypt -> decrypt on arbitrary plaintext frame shapes.
    if let Some(enc) = cryptor.encrypt_frame(codec, u32::from(data[0]) + 1, payload) {
        let _ = cryptor.decrypt_frame(codec, &enc);
    }
});
