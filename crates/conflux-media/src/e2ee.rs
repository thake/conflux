//! WebRTC Frame-Level End-to-End Encryption (E2EE) compatible with LiveKit (`livekit-client`)
//! and Jitsi Meet (`lib-jitsi-meet`) Insertable Streams / SFrame AES-128-GCM wire framing.
//!
//! # Wire Layout
//! ```text
//! +------------------------+---------------------------------+-------------+--------+-----------+
//! | Unencrypted Codec Hdr  | AES-128-GCM Ciphertext + 16B Tag|  12-byte IV | IV Len | Key Index |
//! | (AAD, codec-specific)  | (Annex-B escaped for H.264)     |  (96-bit)   |  (12)  | (0..=255) |
//! +------------------------+---------------------------------+-------------+--------+-----------+
//! ```
//!
//! Unencrypted payload headers (e.g. 10B VP8 keyframe / 3B VP8 delta, H.264 SPS/PPS/NAL headers,
//! 1B VP9/AV1) remain readable by SFUs (LiveKit & JVB) for RTP packetization, keyframe detection,
//! and simulcast layer switching, while authenticating them via AES-GCM AAD so any tampering is
//! rejected at the receiver.

use crate::hwaccel::VideoCodec;
use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::hkdf::{HKDF_SHA256, KeyType, Salt};
use ring::pbkdf2::{self, PBKDF2_HMAC_SHA256};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// Default LiveKit / SFrame PBKDF2 salt for shared-passphrase E2EE rooms.
pub const LIVEKIT_E2EE_SALT: &[u8] = b"LKFrameEncryptionKey";
/// Default Jitsi Insertable Streams PBKDF2 salt.
pub const JITSI_E2EE_SALT: &[u8] = b"JitsiFrameEncryptionKey";

const PBKDF2_ITERATIONS: u32 = 100_000;
const RATCHET_SALT: &[u8] = b"LKFrameRatchetSalt";
const RATCHET_INFO: &[u8] = b"LKFrameRatchetKey";
const AES128_KEY_LEN: usize = 16;
const GCM_TAG_LEN: usize = 16;
const IV_LEN: usize = 12;
const MAX_RATCHET_LOOKAHEAD: usize = 10;

struct Aes128KeyLen;
impl KeyType for Aes128KeyLen {
    fn len(&self) -> usize {
        AES128_KEY_LEN
    }
}

/// Media codec framing hint used to determine how many leading payload bytes stay unencrypted
/// for SFU routing and whether H.264 Annex-B start-code emulation prevention is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum E2eeMediaCodec {
    Opus,
    Vp8,
    Vp9,
    H264,
    Av1,
}

impl From<VideoCodec> for E2eeMediaCodec {
    fn from(v: VideoCodec) -> Self {
        match v {
            VideoCodec::Vp8 => Self::Vp8,
            VideoCodec::Vp9 => Self::Vp9,
            VideoCodec::H264 => Self::H264,
            VideoCodec::Av1 => Self::Av1,
        }
    }
}

/// Raw 128-bit frame encryption key material supporting HKDF-SHA256 ratcheting.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct E2eeKeyMaterial {
    raw: [u8; AES128_KEY_LEN],
}

impl std::fmt::Debug for E2eeKeyMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("E2eeKeyMaterial([REDACTED])")
    }
}

impl E2eeKeyMaterial {
    /// Constructs key material from a raw 128-bit key (e.g. MatrixRTC / Olm / direct key).
    pub fn from_raw_key(raw: [u8; AES128_KEY_LEN]) -> Self {
        Self { raw }
    }

    /// Derives a 128-bit AES-GCM key from a shared room passphrase using PBKDF2-HMAC-SHA256
    /// (100,000 iterations), matching official `livekit-client` (`createKeyMaterialFromString` +
    /// `deriveKeys`) WebCrypto key derivation byte-for-byte.
    pub fn from_passphrase(passphrase: &str, salt: &[u8]) -> Self {
        let mut derived = [0u8; AES128_KEY_LEN];
        let iters = NonZeroU32::new(PBKDF2_ITERATIONS).expect("non-zero iterations");
        pbkdf2::derive(
            PBKDF2_HMAC_SHA256,
            iters,
            salt,
            passphrase.as_bytes(),
            &mut derived,
        );
        Self { raw: derived }
    }

    /// Forward-ratchets this key via HKDF-SHA256 for forward secrecy on participant leave/rotation.
    pub fn ratchet(&self) -> Self {
        let salt = Salt::new(HKDF_SHA256, RATCHET_SALT);
        let prk = salt.extract(&self.raw);
        let mut next = [0u8; AES128_KEY_LEN];
        if let Ok(okm) = prk.expand(&[RATCHET_INFO], Aes128KeyLen) {
            let _ = okm.fill(&mut next);
        }
        Self { raw: next }
    }

    fn to_aead_key(&self) -> LessSafeKey {
        let unbound = UnboundKey::new(&AES_128_GCM, &self.raw).expect("16-byte AES-128-GCM key");
        LessSafeKey::new(unbound)
    }
}

/// Lock-free telemetry snapshot for the UI call header padlock and Live Diagnostics HUD.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct E2eeStatsSnapshot {
    pub enabled: bool,
    pub cipher: &'static str,
    pub key_index: u8,
    pub encrypted_frames: u64,
    pub decrypted_frames: u64,
    pub decrypt_failures: u64,
}

struct KeySlot {
    material: E2eeKeyMaterial,
    aead: LessSafeKey,
}

const MAX_REPLAY_STREAMS: usize = 256;

/// 128-frame sliding replay window keyed by `(key_index, codec, stream_salt)` to block
/// SFrame replay attacks by an untrusted SFU while tolerating UDP reordering.
#[derive(Debug, Clone)]
struct SFrameReplayWindow {
    max_counter: u32,
    mask: u128,
}

impl SFrameReplayWindow {
    fn new(counter: u32) -> Self {
        Self {
            max_counter: counter,
            mask: 1,
        }
    }

    /// Returns `true` if `counter` is fresh and records it; returns `false` on replay/too-old.
    fn check_and_record(&mut self, counter: u32) -> bool {
        if counter > self.max_counter {
            let delta = counter - self.max_counter;
            self.mask = if delta >= 128 {
                1
            } else {
                (self.mask << delta) | 1
            };
            self.max_counter = counter;
            true
        } else {
            let delta = self.max_counter - counter;
            if delta >= 128 || (self.mask & (1u128 << delta)) != 0 {
                return false;
            }
            self.mask |= 1u128 << delta;
            true
        }
    }
}

/// Thread-safe WebRTC Insertable Streams / SFrame frame cryptor shared across a peer's
/// outbound and inbound media paths.
pub struct FrameCryptor {
    enabled: AtomicBool,
    active_key_index: AtomicU8,
    stream_salt: AtomicU32,
    tx_counter: AtomicU32,
    encrypted_frames: AtomicU64,
    decrypted_frames: AtomicU64,
    decrypt_failures: AtomicU64,
    /// Outbound active key isolated from inbound RX key-ring pruning so remote packets
    /// can never evict the local sender's key.
    tx_key: RwLock<Option<(u8, KeySlot)>>,
    /// Inbound decryption key ring (bounded to `MAX_KEY_RING_SIZE`).
    keys: RwLock<HashMap<u8, KeySlot>>,
    /// Per-stream SFrame replay protection windows.
    rx_replay: RwLock<HashMap<(u8, E2eeMediaCodec, u32), SFrameReplayWindow>>,
}

pub type SharedFrameCryptor = Arc<FrameCryptor>;

impl std::fmt::Debug for FrameCryptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameCryptor")
            .field("stats", &self.stats())
            .finish()
    }
}

impl FrameCryptor {
    /// Creates an enabled cryptor seeded with `key` at `key_index = 0`.
    pub fn new(key: E2eeKeyMaterial) -> SharedFrameCryptor {
        let tx_slot = KeySlot {
            aead: key.to_aead_key(),
            material: key.clone(),
        };
        let mut map = HashMap::new();
        let aead = key.to_aead_key();
        map.insert(
            0,
            KeySlot {
                material: key,
                aead,
            },
        );
        // Random per-session 32-bit IV salt so counters never repeat across reconnects.
        let salt = random_stream_salt();
        Arc::new(Self {
            enabled: AtomicBool::new(true),
            active_key_index: AtomicU8::new(0),
            stream_salt: AtomicU32::new(salt),
            tx_counter: AtomicU32::new(0),
            encrypted_frames: AtomicU64::new(0),
            decrypted_frames: AtomicU64::new(0),
            decrypt_failures: AtomicU64::new(0),
            tx_key: RwLock::new(Some((0, tx_slot))),
            keys: RwLock::new(map),
            rx_replay: RwLock::new(HashMap::new()),
        })
    }

    /// Creates a disabled pass-through cryptor (can be activated later via [`Self::set_key`]).
    pub fn disabled() -> SharedFrameCryptor {
        Arc::new(Self {
            enabled: AtomicBool::new(false),
            active_key_index: AtomicU8::new(0),
            stream_salt: AtomicU32::new(random_stream_salt()),
            tx_counter: AtomicU32::new(0),
            encrypted_frames: AtomicU64::new(0),
            decrypted_frames: AtomicU64::new(0),
            decrypt_failures: AtomicU64::new(0),
            tx_key: RwLock::new(None),
            keys: RwLock::new(HashMap::new()),
            rx_replay: RwLock::new(HashMap::new()),
        })
    }

    pub fn from_passphrase(passphrase: &str, salt: &[u8]) -> SharedFrameCryptor {
        Self::new(E2eeKeyMaterial::from_passphrase(passphrase, salt))
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Installs or rotates a key at `key_index` and activates it for subsequent outbound frames.
    pub fn set_key(&self, key_index: u8, key: E2eeKeyMaterial) {
        let tx_slot = KeySlot {
            aead: key.to_aead_key(),
            material: key.clone(),
        };
        if let Ok(mut tx) = self.tx_key.write() {
            *tx = Some((key_index, tx_slot));
        }
        let aead = key.to_aead_key();
        if let Ok(mut map) = self.keys.write() {
            map.insert(
                key_index,
                KeySlot {
                    material: key,
                    aead,
                },
            );
            prune_key_ring(&mut map, key_index);
        }
        self.tx_counter.store(0, Ordering::Relaxed);
        self.active_key_index.store(key_index, Ordering::Relaxed);
        self.enabled.store(true, Ordering::Relaxed);
    }

    /// Ratchets the currently active key forward in place (incrementing `key_index` wrapping
    /// `u8` so receivers can recognize or ratchet-sync seamlessly) and returns the new key index.
    pub fn ratchet_active_key(&self) -> u8 {
        let cur_idx = self.active_key_index.load(Ordering::Relaxed);
        let next_idx = cur_idx.wrapping_add(1);
        let next_mat_opt = self.tx_key.write().ok().and_then(|mut tx| {
            let (_, cur_slot) = tx.as_ref()?;
            let next_mat = cur_slot.material.ratchet();
            let next_aead = next_mat.to_aead_key();
            *tx = Some((
                next_idx,
                KeySlot {
                    material: next_mat.clone(),
                    aead: next_aead,
                },
            ));
            Some(next_mat)
        });
        if let Some(next_mat) = next_mat_opt {
            if let Ok(mut map) = self.keys.write() {
                let next_aead = next_mat.to_aead_key();
                map.insert(
                    next_idx,
                    KeySlot {
                        material: next_mat,
                        aead: next_aead,
                    },
                );
                prune_key_ring(&mut map, next_idx);
            }
            self.tx_counter.store(0, Ordering::Relaxed);
            self.active_key_index.store(next_idx, Ordering::Relaxed);
            next_idx
        } else {
            cur_idx
        }
    }

    pub fn stats(&self) -> E2eeStatsSnapshot {
        let enabled = self.is_enabled();
        E2eeStatsSnapshot {
            enabled,
            cipher: if enabled { "AES-128-GCM" } else { "Off" },
            key_index: self.active_key_index.load(Ordering::Relaxed),
            encrypted_frames: self.encrypted_frames.load(Ordering::Relaxed),
            decrypted_frames: self.decrypted_frames.load(Ordering::Relaxed),
            decrypt_failures: self.decrypt_failures.load(Ordering::Relaxed),
        }
    }

    /// Encrypts an outbound encoded audio or video frame in-place-compatible format while
    /// preserving codec-specific SFU routing headers. Returns `None` if no active key exists.
    pub fn encrypt_frame(
        &self,
        codec: E2eeMediaCodec,
        timestamp_hint: u32,
        plaintext: &[u8],
    ) -> Option<Vec<u8>> {
        if !self.is_enabled() {
            return Some(plaintext.to_vec());
        }
        if plaintext.is_empty() {
            return Some(Vec::new());
        }
        // Prevent 32-bit TX nonce counter wraparound by ratcheting before exhaustion.
        if self.tx_counter.load(Ordering::Relaxed) >= u32::MAX - 1 {
            self.ratchet_active_key();
        }
        let counter = loop {
            let cur = self.tx_counter.load(Ordering::Relaxed);
            if cur == u32::MAX {
                return None;
            }
            if self
                .tx_counter
                .compare_exchange_weak(cur, cur + 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                break cur;
            }
        };

        let tx_guard = self.tx_key.read().ok()?;
        let (key_index, slot) = tx_guard.as_ref()?;

        let unenc_len = unencrypted_prefix_len(codec, plaintext).min(plaintext.len());
        let header = &plaintext[..unenc_len];
        let body = &plaintext[unenc_len..];

        let salt = self.stream_salt.load(Ordering::Relaxed);
        let mut iv = [0u8; IV_LEN];
        iv[0..4].copy_from_slice(&salt.to_be_bytes());
        iv[4..8].copy_from_slice(&timestamp_hint.to_be_bytes());
        iv[8..12].copy_from_slice(&counter.to_be_bytes());

        let nonce = Nonce::assume_unique_for_key(iv);
        let mut sealed = Vec::with_capacity(body.len() + GCM_TAG_LEN + IV_LEN + 2);
        sealed.extend_from_slice(body);
        slot.aead
            .seal_in_place_append_tag(nonce, Aad::from(header), &mut sealed)
            .ok()?;
        sealed.extend_from_slice(&iv);
        sealed.push(IV_LEN as u8);
        sealed.push(*key_index);

        let mut out = Vec::with_capacity(unenc_len + sealed.len() + 16);
        out.extend_from_slice(header);
        if codec == E2eeMediaCodec::H264 {
            write_annexb_escaped(&sealed, &mut out);
        } else {
            out.extend_from_slice(&sealed);
        }
        self.encrypted_frames.fetch_add(1, Ordering::Relaxed);
        Some(out)
    }

    fn accept_replay(&self, key_index: u8, codec: E2eeMediaCodec, iv: &[u8; IV_LEN]) -> bool {
        let stream_id = u32::from_be_bytes([iv[0], iv[1], iv[2], iv[3]]);
        let counter = u32::from_be_bytes([iv[8], iv[9], iv[10], iv[11]]);
        let Ok(mut replay) = self.rx_replay.write() else {
            return false;
        };
        let key = (key_index, codec, stream_id);
        if let Some(win) = replay.get_mut(&key) {
            return win.check_and_record(counter);
        }
        if replay.len() >= MAX_REPLAY_STREAMS {
            // Evict entries belonging to older key indices first, or clear one slot.
            replay.retain(|(ki, _, _), _| *ki == key_index);
            if replay.len() >= MAX_REPLAY_STREAMS
                && let Some(evict_key) = replay.keys().next().copied()
            {
                replay.remove(&evict_key);
            }
        }
        replay.insert(key, SFrameReplayWindow::new(counter));
        true
    }

    /// Decrypts an inbound E2EE audio or video frame. Automatically searches the installed
    /// key ring and performs forward ratchet lookahead (up to 10 steps) if the sender rotated
    /// keys mid-call. Returns `None` if authentication or replay check fails.
    pub fn decrypt_frame(&self, codec: E2eeMediaCodec, frame: &[u8]) -> Option<Vec<u8>> {
        if !self.is_enabled() {
            return Some(frame.to_vec());
        }
        let unenc_len = unencrypted_prefix_len(codec, frame).min(frame.len());
        let header = &frame[..unenc_len];
        let tail_raw = &frame[unenc_len..];

        let unescaped_buf;
        let tail: &[u8] = if codec == E2eeMediaCodec::H264 {
            unescaped_buf = unescape_annexb(tail_raw);
            &unescaped_buf
        } else {
            tail_raw
        };

        // Minimum trailer: 16B GCM tag + 12B IV + 1B iv_len + 1B key_index
        if tail.len() < GCM_TAG_LEN + IV_LEN + 2 {
            self.decrypt_failures.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let key_index = tail[tail.len() - 1];
        let iv_len = tail[tail.len() - 2] as usize;
        if iv_len != IV_LEN || tail.len() < GCM_TAG_LEN + iv_len + 2 {
            self.decrypt_failures.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let iv_start = tail.len() - 2 - iv_len;
        let mut iv = [0u8; IV_LEN];
        iv.copy_from_slice(&tail[iv_start..iv_start + IV_LEN]);
        let ciphertext_and_tag = &tail[..iv_start];

        // 1. Fast path: if `key_index` is already in the RX ring, authenticate against it ONLY
        //    (never fall through to 10x ratchet lookahead on forged packets for a known key_index).
        if let Ok(keys) = self.keys.read()
            && let Some(slot) = keys.get(&key_index)
        {
            if let Some(plain_body) = try_open(&slot.aead, iv, header, ciphertext_and_tag) {
                drop(keys);
                if !self.accept_replay(key_index, codec, &iv) {
                    self.decrypt_failures.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                let mut out = Vec::with_capacity(header.len() + plain_body.len());
                out.extend_from_slice(header);
                out.extend_from_slice(&plain_body);
                self.decrypted_frames.fetch_add(1, Ordering::Relaxed);
                return Some(out);
            }
            self.decrypt_failures.fetch_add(1, Ordering::Relaxed);
            return None;
        }

        // 2. Ratchet lookahead: only when `key_index` is unknown, locate the closest preceding
        //    key within `1..=MAX_RATCHET_LOOKAHEAD` and ratchet the exact distance `dist` so an
        //    unauthenticated `key_index` byte flip cannot install an arbitrary index.
        let seed_candidate: Option<(u8, E2eeKeyMaterial)> =
            self.keys.read().ok().and_then(|keys| {
                let mut best = keys
                    .iter()
                    .filter_map(|(&idx, slot)| {
                        let dist = key_index.wrapping_sub(idx);
                        (1..=MAX_RATCHET_LOOKAHEAD as u8)
                            .contains(&dist)
                            .then_some((dist, slot.material.clone()))
                    })
                    .min_by_key(|(dist, _)| *dist);
                if let Ok(tx_g) = self.tx_key.read()
                    && let Some((tx_idx, tx_slot)) = tx_g.as_ref()
                {
                    let dist = key_index.wrapping_sub(*tx_idx);
                    if (1..=MAX_RATCHET_LOOKAHEAD as u8).contains(&dist)
                        && best.as_ref().is_none_or(|(bd, _)| dist < *bd)
                    {
                        best = Some((dist, tx_slot.material.clone()));
                    }
                }
                best
            });
        if let Some((dist, mut mat)) = seed_candidate {
            for _ in 0..dist {
                mat = mat.ratchet();
            }
            let cand = mat.to_aead_key();
            if let Some(plain_body) = try_open(&cand, iv, header, ciphertext_and_tag) {
                if !self.accept_replay(key_index, codec, &iv) {
                    self.decrypt_failures.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                if let Ok(mut keys) = self.keys.write() {
                    keys.insert(
                        key_index,
                        KeySlot {
                            material: mat,
                            aead: cand,
                        },
                    );
                    prune_key_ring(&mut keys, key_index);
                }
                let mut out = Vec::with_capacity(header.len() + plain_body.len());
                out.extend_from_slice(header);
                out.extend_from_slice(&plain_body);
                self.decrypted_frames.fetch_add(1, Ordering::Relaxed);
                return Some(out);
            }
        }

        self.decrypt_failures.fetch_add(1, Ordering::Relaxed);
        None
    }
}

fn random_stream_salt() -> u32 {
    let ub = *uuid::Uuid::new_v4().as_bytes();
    u32::from_be_bytes([ub[0], ub[1], ub[2], ub[3]])
}

/// Keeps at most 8 keys in the sliding window ending at `newest_idx` (wrapping `u8`),
/// ensuring forward-secrecy eviction and bounded memory without ever dropping `newest_idx`.
fn prune_key_ring(map: &mut HashMap<u8, KeySlot>, newest_idx: u8) {
    map.retain(|&idx, _| newest_idx.wrapping_sub(idx) < 8);
}

fn try_open(key: &LessSafeKey, iv: [u8; IV_LEN], aad: &[u8], ct_tag: &[u8]) -> Option<Vec<u8>> {
    let mut buf = ct_tag.to_vec();
    let nonce = Nonce::assume_unique_for_key(iv);
    let plain = key.open_in_place(nonce, Aad::from(aad), &mut buf).ok()?;
    let len = plain.len();
    buf.truncate(len);
    Some(buf)
}

/// Computes the codec-specific unencrypted prefix length kept in cleartext for SFU routing.
fn unencrypted_prefix_len(codec: E2eeMediaCodec, frame: &[u8]) -> usize {
    match codec {
        // Both `livekit-client` (`UNENCRYPTED_BYTES.audio = 1`) and `lib-jitsi-meet`
        // (`UNENCRYPTED_BYTES.undefined = 1`) keep the 1-byte Opus TOC byte in cleartext as AAD.
        E2eeMediaCodec::Opus => 1.min(frame.len()),
        E2eeMediaCodec::Vp8 => {
            if frame.is_empty() {
                0
            } else if (frame[0] & 0x01) == 0 {
                // VP8 keyframe: preserve 10-byte uncompressed data chunk (width/height/sync code)
                10.min(frame.len())
            } else {
                // VP8 interframe: preserve 3-byte frame tag
                3.min(frame.len())
            }
        }
        E2eeMediaCodec::Vp9 | E2eeMediaCodec::Av1 => 1.min(frame.len()),
        E2eeMediaCodec::H264 => h264_unencrypted_prefix_len(frame),
    }
}

/// Keeps leading Annex-B SPS (7), PPS (8), SEI (6), AUD (9) NAL units AND the first coded slice
/// NAL start code + 1-byte NAL header unencrypted so SFUs and `str0m` packetize H.264 cleanly.
fn h264_unencrypted_prefix_len(frame: &[u8]) -> usize {
    let mut i = 0usize;
    while i + 3 < frame.len() {
        let sc_len = if i + 4 <= frame.len() && frame[i..i + 4] == [0, 0, 0, 1] {
            4
        } else if frame[i..i + 3] == [0, 0, 1] {
            3
        } else {
            i += 1;
            continue;
        };
        let nal_hdr_pos = i + sc_len;
        if nal_hdr_pos >= frame.len() {
            return frame.len();
        }
        let nal_type = frame[nal_hdr_pos] & 0x1F;
        // Coded slice (1..=5): keep start code + NAL header (+ 1 extra byte) in clear, encrypt rest
        if (1..=5).contains(&nal_type) {
            return (nal_hdr_pos + 2).min(frame.len());
        }
        // Skip parameter sets (SPS/PPS/SEI/AUD) to next start code
        i = nal_hdr_pos + 1;
    }
    0
}

/// Inserts H.264 Annex-B emulation-prevention bytes (`00 00 03`) so ciphertext never contains
/// accidental `00 00 00`, `00 00 01`, `00 00 02`, or `00 00 03` NAL start-code sequences.
fn write_annexb_escaped(input: &[u8], out: &mut Vec<u8>) {
    let mut zeros = 0u8;
    for &b in input {
        if zeros == 2 && b <= 0x03 {
            out.push(0x03);
            zeros = 0;
        }
        out.push(b);
        if b == 0 {
            zeros = zeros.saturating_add(1).min(2);
        } else {
            zeros = 0;
        }
    }
}

/// Reverses [`write_annexb_escaped`] (`00 00 03 xx` -> `00 00 xx`).
fn unescape_annexb(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut zeros = 0u8;
    for &b in input {
        if zeros == 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0 {
            zeros = zeros.saturating_add(1).min(2);
        } else {
            zeros = 0;
        }
    }
    out
}

static GLOBAL_E2EE_PASSPHRASE: OnceLock<RwLock<Option<Zeroizing<String>>>> = OnceLock::new();

fn global_passphrase_lock() -> &'static RwLock<Option<Zeroizing<String>>> {
    GLOBAL_E2EE_PASSPHRASE.get_or_init(|| {
        let initial = std::env::var("CONFLUX_E2EE_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(Zeroizing::new);
        RwLock::new(initial)
    })
}

/// Sets or clears the process-wide E2EE room passphrase (configured from Join/Settings UI or
/// `CONFLUX_E2EE_KEY` env var). Empty / `None` disables E2EE for new sessions.
pub fn set_global_e2ee_passphrase(passphrase: Option<String>) {
    let cleaned = passphrase
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(Zeroizing::new);
    if let Ok(mut guard) = global_passphrase_lock().write() {
        *guard = cleaned;
    }
}

/// Returns the currently configured process-wide E2EE room passphrase, if any.
pub fn global_e2ee_passphrase() -> Option<String> {
    global_passphrase_lock()
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|z| z.as_str().to_string()))
}

/// Builds a [`SharedFrameCryptor`] from the global E2EE passphrase (if configured) using `salt`.
pub fn global_frame_cryptor(salt: &[u8]) -> Option<SharedFrameCryptor> {
    let pass = global_e2ee_passphrase()?;
    Some(FrameCryptor::from_passphrase(&pass, salt))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_vp8_h264_vp9_av1_and_opus_frames_with_sframe_headers() {
        let alice = FrameCryptor::from_passphrase("super-secret-room-key", LIVEKIT_E2EE_SALT);
        let bob = FrameCryptor::from_passphrase("super-secret-room-key", LIVEKIT_E2EE_SALT);
        let eve = FrameCryptor::from_passphrase("wrong-passphrase", LIVEKIT_E2EE_SALT);

        // 1. VP8 keyframe (P=0) preserves 10-byte cleartext header for SFU keyframe detection
        let mut vp8_kf = vec![0x10u8; 256];
        vp8_kf[0] = 0x30; // keyframe
        vp8_kf[3..6].copy_from_slice(&[0x9D, 0x01, 0x2A]); // VP8 sync code
        let enc_kf = alice
            .encrypt_frame(E2eeMediaCodec::Vp8, 9000, &vp8_kf)
            .unwrap();
        assert_eq!(
            &enc_kf[..10],
            &vp8_kf[..10],
            "VP8 10B keyframe header must stay clear"
        );
        assert_ne!(
            &enc_kf[10..40],
            &vp8_kf[10..40],
            "VP8 payload must be encrypted"
        );
        assert_eq!(
            bob.decrypt_frame(E2eeMediaCodec::Vp8, &enc_kf).unwrap(),
            vp8_kf
        );
        assert!(eve.decrypt_frame(E2eeMediaCodec::Vp8, &enc_kf).is_none());

        // Tampering with the cleartext VP8 header must fail AAD authentication!
        let mut tampered = enc_kf.clone();
        tampered[2] ^= 0xFF;
        assert!(bob.decrypt_frame(E2eeMediaCodec::Vp8, &tampered).is_none());

        // 2. H.264 Annex-B with SPS + PPS + IDR slice keeps SPS/PPS/IDR header intact and escapes start codes
        let mut h264 = Vec::new();
        h264.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x1F]); // SPS
        h264.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80]); // PPS
        h264.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x00, 0x00, 0x01, 0xAA, 0xBB, 0xCC]); // IDR
        let enc_h264 = alice
            .encrypt_frame(E2eeMediaCodec::H264, 18000, &h264)
            .unwrap();
        assert!(enc_h264.starts_with(&[0, 0, 0, 1, 0x67, 0x42, 0xE0, 0x1F]));
        // Ensure encrypted tail contains zero accidental 00 00 01 start codes!
        let enc_tail = &enc_h264[22..];
        assert!(
            !enc_tail
                .windows(3)
                .any(|w| w == [0, 0, 1] || w == [0, 0, 0]),
            "H.264 E2EE body must not contain raw Annex-B start codes"
        );
        assert_eq!(
            bob.decrypt_frame(E2eeMediaCodec::H264, &enc_h264).unwrap(),
            h264
        );

        // 3. Opus, VP9 & AV1 roundtrips
        let opus = vec![0xFC, 0xFF, 0xFE, 0x11, 0x22, 0x33, 0x44];
        let enc_opus = alice
            .encrypt_frame(E2eeMediaCodec::Opus, 480, &opus)
            .unwrap();
        assert_eq!(
            bob.decrypt_frame(E2eeMediaCodec::Opus, &enc_opus).unwrap(),
            opus
        );

        let vp9 = vec![0x82, 0x49, 0x83, 0x42, 0x55, 0x66, 0x77];
        let enc_vp9 = alice
            .encrypt_frame(E2eeMediaCodec::Vp9, 27000, &vp9)
            .unwrap();
        assert_eq!(enc_vp9[0], vp9[0]);
        assert_eq!(
            bob.decrypt_frame(E2eeMediaCodec::Vp9, &enc_vp9).unwrap(),
            vp9
        );

        let av1 = vec![0x12, 0x00, 0x0A, 0x0B, 0x0C, 0x0D];
        let enc_av1 = alice
            .encrypt_frame(E2eeMediaCodec::Av1, 36000, &av1)
            .unwrap();
        assert_eq!(
            bob.decrypt_frame(E2eeMediaCodec::Av1, &enc_av1).unwrap(),
            av1
        );
    }

    #[test]
    fn key_ratchet_forward_secrecy_syncs_automatically_on_receiver() {
        let alice = FrameCryptor::from_passphrase("ratchet-pass", JITSI_E2EE_SALT);
        let bob = FrameCryptor::from_passphrase("ratchet-pass", JITSI_E2EE_SALT);

        let new_idx = alice.ratchet_active_key();
        assert_eq!(new_idx, 1);
        let new_idx2 = alice.ratchet_active_key();
        assert_eq!(new_idx2, 2);

        let frame = vec![0x11u8; 64];
        let encrypted = alice
            .encrypt_frame(E2eeMediaCodec::Vp8, 9999, &frame)
            .unwrap();
        // Bob is still at key_index=0 -> receiver automatically ratchets forward 2 steps and decrypts!
        let decrypted = bob
            .decrypt_frame(E2eeMediaCodec::Vp8, &encrypted)
            .expect("receiver ratchet lookahead must decrypt rotated key");
        assert_eq!(decrypted, frame);

        let st = bob.stats();
        assert!(st.enabled);
        assert_eq!(st.cipher, "AES-128-GCM");
        assert_eq!(st.decrypted_frames, 1);
        assert_eq!(st.decrypt_failures, 0);
    }

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn livekit_and_jitsi_webcrypto_sframe_golden_vector_interop() {
        // Golden vectors generated directly by V8 WebCrypto (`crypto.subtle`) implementing
        // official `livekit-client` (`PBKDF2-HMAC-SHA256` 100k iterations, salt="LKFrameEncryptionKey",
        // 128-bit AES-GCM, 1B unencrypted Opus TOC + 10B unencrypted VP8 keyframe header).
        let cryptor = FrameCryptor::from_passphrase("conflux-interop-secret", LIVEKIT_E2EE_SALT);

        let opus_wire = hex_to_bytes(
            "f8ade997a8870182cfd34d76a0c99584be80ae8831010102030405060708090a0b0c0c00",
        );
        let opus_plain = cryptor
            .decrypt_frame(E2eeMediaCodec::Opus, &opus_wire)
            .expect("must decrypt official livekit-client/Jitsi WebCrypto Opus E2EE frame");
        assert_eq!(opus_plain, hex_to_bytes("f81122334455"));

        // Outbound Conflux Opus frame must preserve the 1-byte Opus TOC header in cleartext
        let enc_opus = cryptor
            .encrypt_frame(E2eeMediaCodec::Opus, 480, &opus_plain)
            .unwrap();
        assert_eq!(enc_opus[0], 0xf8, "Opus TOC byte must remain unencrypted");

        let vp8_wire = hex_to_bytes(
            "1000009d012a8002e001167068313ce56fee3e9741de09979facd7d9e20ec4d80102030405060708090a0b0c0c00",
        );
        let vp8_plain = cryptor
            .decrypt_frame(E2eeMediaCodec::Vp8, &vp8_wire)
            .expect("must decrypt official livekit-client WebCrypto VP8 keyframe E2EE frame");
        assert_eq!(vp8_plain, hex_to_bytes("1000009d012a8002e001aabbccddeeff"));
    }

    #[test]
    fn ratchet_active_key_bounds_keyring_and_survives_256_wraparound() {
        let alice = FrameCryptor::from_passphrase("wrap-secret", LIVEKIT_E2EE_SALT);
        for step in 1..=260 {
            let idx = alice.ratchet_active_key();
            assert_eq!(idx, (step % 256) as u8);
            assert!(
                alice.keys.read().unwrap().len() <= 8,
                "key ring exceeded 8 keys at ratchet step {step}"
            );
            let enc = alice.encrypt_frame(E2eeMediaCodec::Opus, step as u32, &[0xF8, 1, 2, 3]);
            assert!(
                enc.is_some(),
                "encrypt_frame failed after ratchet step {step} (idx={idx})"
            );
        }
    }

    #[test]
    fn receiver_ratchet_lookahead_continues_past_10_rotations_and_stays_bounded() {
        let alice = FrameCryptor::from_passphrase("long-call-secret", LIVEKIT_E2EE_SALT);
        let bob = FrameCryptor::from_passphrase("long-call-secret", LIVEKIT_E2EE_SALT);
        let payload = vec![0xF8, 0x11, 0x22, 0x33, 0x44];
        for step in 1..=15u32 {
            alice.ratchet_active_key();
            let enc = alice
                .encrypt_frame(E2eeMediaCodec::Opus, step * 960, &payload)
                .unwrap();
            let dec = bob.decrypt_frame(E2eeMediaCodec::Opus, &enc);
            assert_eq!(
                dec.as_deref(),
                Some(payload.as_slice()),
                "failed to decrypt at ratchet step {step}"
            );
            assert!(
                bob.keys.read().unwrap().len() <= 8,
                "receiver key ring exceeded 8 keys at ratchet step {step}"
            );
        }
    }

    #[test]
    fn disabled_then_set_key_uses_random_stream_salt_to_prevent_nonce_reuse() {
        let key = E2eeKeyMaterial::from_passphrase("shared-room", LIVEKIT_E2EE_SALT);
        let a = FrameCryptor::disabled();
        let b = FrameCryptor::disabled();
        a.set_key(0, key.clone());
        b.set_key(0, key);
        let plain = [0xF8, 1, 2, 3, 4, 5];
        let enc_a = a.encrypt_frame(E2eeMediaCodec::Opus, 960, &plain).unwrap();
        let enc_b = b.encrypt_frame(E2eeMediaCodec::Opus, 960, &plain).unwrap();
        let iv_a = &enc_a[enc_a.len() - 14..enc_a.len() - 2];
        let iv_b = &enc_b[enc_b.len() - 14..enc_b.len() - 2];
        assert_ne!(
            iv_a, iv_b,
            "two peers activated via disabled()+set_key() must not reuse AES-GCM IV"
        );
    }

    #[test]
    fn forged_key_index_trailer_cannot_evict_sender_tx_key_and_replays_are_rejected() {
        let alice = FrameCryptor::from_passphrase("sec-02-pass", LIVEKIT_E2EE_SALT);
        let bob = FrameCryptor::from_passphrase("sec-02-pass", LIVEKIT_E2EE_SALT);
        alice.ratchet_active_key();
        let valid = alice
            .encrypt_frame(E2eeMediaCodec::Opus, 960, &[0xF8, 1, 2, 3, 4])
            .unwrap();

        // Tamper unauthenticated key_index trailer from 1 -> 200: must be rejected and NEVER evict bob's TX key
        let mut forged = valid.clone();
        *forged.last_mut().unwrap() = 200;
        assert!(bob.decrypt_frame(E2eeMediaCodec::Opus, &forged).is_none());
        assert!(
            bob.encrypt_frame(E2eeMediaCodec::Opus, 960, &[0xF8, 9, 8, 7])
                .is_some(),
            "inbound forged key_index must never evict local sender TX key"
        );

        // Even if Alice ratchets 10 times (evicting idx 0 from bob's RX ring), Bob's TX key still works
        for step in 2..=12u32 {
            alice.ratchet_active_key();
            let enc = alice
                .encrypt_frame(E2eeMediaCodec::Opus, step * 960, &[0xF8, 1, 2, 3])
                .unwrap();
            assert!(bob.decrypt_frame(E2eeMediaCodec::Opus, &enc).is_some());
            // Replaying the exact same frame must be rejected (SFrame replay protection)
            assert!(bob.decrypt_frame(E2eeMediaCodec::Opus, &enc).is_none());
        }
        assert!(
            bob.encrypt_frame(E2eeMediaCodec::Opus, 1234, &[0xF8, 5, 6, 7])
                .is_some(),
            "remote key rotations must never evict local sender TX key"
        );

        // Counter exhaustion auto-ratchets instead of wrapping nonce under the same key
        let prev_idx = bob.stats().key_index;
        bob.tx_counter.store(u32::MAX - 1, Ordering::Relaxed);
        assert!(
            bob.encrypt_frame(E2eeMediaCodec::Opus, 2000, &[0xF8, 7, 8, 9])
                .is_some()
        );
        assert_eq!(bob.stats().key_index, prev_idx.wrapping_add(1));
    }
}
