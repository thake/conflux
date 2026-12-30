//! Pure-core H.264 SPS VUI low-latency normalization for WebRTC SFrame E2EE interoperability.
//!
//! Chromium's `webrtc::SpsVuiRewriter` runs inside `RtpVideoStreamReceiver2` *before* WebRTC
//! Insertable Streams (`createEncodedStreams()`) decrypts SFrame payloads. When a hardware
//! encoder (such as GStreamer VA-API `vah264enc`) writes `bitstream_restriction_flag = 1`,
//! `max_num_reorder_frames = 0`, and `max_dec_frame_buffering > max_num_ref_frames` (e.g. `2`
//! while `max_num_ref_frames = 1`), Chromium rewrites `max_dec_frame_buffering` down to
//! `max_num_ref_frames` before passing the SPS+PPS+IDR header as AES-GCM AAD — breaking SFrame
//! authentication on keyframes.
//!
//! Normalizing that single VUI field in the SPS NALU before SFrame AAD computation and wire
//! transmission makes Conflux's GPU H.264 keyframes byte-for-byte invariant across Chromium's
//! `SpsVuiRewriter` while remaining a no-op on Chrome/OpenH264 SPS NALUs that already satisfy
//! `max_dec_frame_buffering <= max_num_ref_frames`.

use super::{unescape_annexb, write_annexb_escaped};

struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn total_bits(&self) -> usize {
        self.data.len().saturating_mul(8)
    }

    fn read_bit(&mut self) -> Option<u8> {
        if self.bit_pos >= self.total_bits() {
            return None;
        }
        let byte = self.data[self.bit_pos / 8];
        let shift = 7 - (self.bit_pos % 8);
        self.bit_pos += 1;
        Some((byte >> shift) & 1)
    }

    fn read_bits(&mut self, n: usize) -> Option<u32> {
        if n > 32 || self.bit_pos.checked_add(n)? > self.total_bits() {
            return None;
        }
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | u32::from(self.read_bit()?);
        }
        Some(v)
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros)?;
        ((1u32 << zeros) - 1).checked_add(suffix)
    }

    fn read_se(&mut self) -> Option<i32> {
        let ue = self.read_ue()?;
        let mag = ue.div_ceil(2) as i32;
        Some(if ue & 1 == 1 { mag } else { -mag })
    }

    fn skip_scaling_list(&mut self, size: usize) -> Option<()> {
        let mut last = 8i32;
        let mut next = 8i32;
        for _ in 0..size {
            if next != 0 {
                let delta = self.read_se()?;
                next = (last + delta + 256) % 256;
            }
            if next != 0 {
                last = next;
            }
        }
        Some(())
    }

    fn skip_hrd_parameters(&mut self) -> Option<()> {
        let cpb_cnt_minus1 = self.read_ue()? as usize;
        if cpb_cnt_minus1 > 31 {
            return None;
        }
        self.read_bits(8)?; // bit_rate_scale (4) + cpb_size_scale (4)
        for _ in 0..=cpb_cnt_minus1 {
            self.read_ue()?; // bit_rate_value_minus1
            self.read_ue()?; // cpb_size_value_minus1
            self.read_bit()?; // cbr_flag
        }
        self.read_bits(20)?; // 4 × 5-bit delay/offset lengths
        Some(())
    }
}

fn push_bits(bits: &mut Vec<u8>, src: &[u8], start_bit: usize, end_bit: usize) {
    for p in start_bit..end_bit {
        let b = (src[p / 8] >> (7 - (p % 8))) & 1;
        bits.push(b);
    }
}

fn push_ue(bits: &mut Vec<u8>, val: u32) {
    let code_num = u64::from(val) + 1;
    let leading_zeros = (63 - code_num.leading_zeros()) as usize;
    for _ in 0..leading_zeros {
        bits.push(0);
    }
    for shift in (0..=leading_zeros).rev() {
        bits.push(((code_num >> shift) & 1) as u8);
    }
}

fn pack_bits_to_rbsp(bits: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(bits.len().div_ceil(8));
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for (i, &b) in chunk.iter().enumerate() {
            byte |= (b & 1) << (7 - i);
        }
        rbsp.push(byte);
    }
    rbsp
}

/// If `sps_nalu` (starting with the 1-byte NAL header, `nal_type == 7`) declares
/// `vui_parameters_present_flag = 1`, `bitstream_restriction_flag = 1`,
/// `max_num_reorder_frames = 0`, and `max_dec_frame_buffering > max_num_ref_frames`, returns a
/// rewritten SPS NALU with `max_dec_frame_buffering = max_num_ref_frames` (matching Chromium's
/// `webrtc::SpsVuiRewriter`). Returns `None` when no rewrite is needed or the SPS cannot be parsed.
pub(crate) fn normalize_h264_sps_vui_for_webrtc(sps_nalu: &[u8]) -> Option<Vec<u8>> {
    if sps_nalu.len() < 4 || (sps_nalu[0] & 0x1F) != 7 {
        return None;
    }
    let rbsp = unescape_annexb(&sps_nalu[1..], 0);
    let mut r = BitReader::new(&rbsp);

    let profile_idc = r.read_bits(8)?;
    r.read_bits(8)?; // constraint_set flags + reserved
    r.read_bits(8)?; // level_idc
    r.read_ue()?; // seq_parameter_set_id

    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        let chroma_format_idc = r.read_ue()?;
        if chroma_format_idc == 3 {
            r.read_bit()?; // separate_colour_plane_flag
        }
        r.read_ue()?; // bit_depth_luma_minus8
        r.read_ue()?; // bit_depth_chroma_minus8
        r.read_bit()?; // qpprime_y_zero_transform_bypass_flag
        if r.read_bit()? == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                if r.read_bit()? == 1 {
                    r.skip_scaling_list(if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }

    r.read_ue()?; // log2_max_frame_num_minus4
    let pic_order_cnt_type = r.read_ue()?;
    if pic_order_cnt_type == 0 {
        r.read_ue()?; // log2_max_pic_order_cnt_lsb_minus4
    } else if pic_order_cnt_type == 1 {
        r.read_bit()?; // delta_pic_order_always_zero_flag
        r.read_se()?; // offset_for_non_ref_pic
        r.read_se()?; // offset_for_top_to_bottom_field
        let n_ref = r.read_ue()? as usize;
        if n_ref > 256 {
            return None;
        }
        for _ in 0..n_ref {
            r.read_se()?;
        }
    }

    let max_num_ref_frames = r.read_ue()?;
    r.read_bit()?; // gaps_in_frame_num_value_allowed_flag
    r.read_ue()?; // pic_width_in_mbs_minus1
    r.read_ue()?; // pic_height_in_map_units_minus1
    let frame_mbs_only_flag = r.read_bit()?;
    if frame_mbs_only_flag == 0 {
        r.read_bit()?; // mb_adaptive_frame_field_flag
    }
    r.read_bit()?; // direct_8x8_inference_flag
    if r.read_bit()? == 1 {
        for _ in 0..4 {
            r.read_ue()?; // frame_crop_*_offset
        }
    }
    if r.read_bit()? == 0 {
        return None; // vui_parameters_present_flag == 0
    }

    // VUI parameters
    if r.read_bit()? == 1 {
        // aspect_ratio_info_present_flag
        if r.read_bits(8)? == 255 {
            r.read_bits(32)?; // sar_width (16) + sar_height (16)
        }
    }
    if r.read_bit()? == 1 {
        r.read_bit()?; // overscan_appropriate_flag
    }
    if r.read_bit()? == 1 {
        r.read_bits(4)?; // video_format (3) + video_full_range_flag (1)
        if r.read_bit()? == 1 {
            r.read_bits(24)?; // colour_primaries + transfer_characteristics + matrix_coefficients
        }
    }
    if r.read_bit()? == 1 {
        r.read_ue()?; // chroma_sample_loc_type_top_field
        r.read_ue()?; // chroma_sample_loc_type_bottom_field
    }
    if r.read_bit()? == 1 {
        r.read_bits(32)?; // num_units_in_tick
        r.read_bits(32)?; // time_scale
        r.read_bit()?; // fixed_frame_rate_flag
    }
    let nal_hrd = r.read_bit()?;
    if nal_hrd == 1 {
        r.skip_hrd_parameters()?;
    }
    let vcl_hrd = r.read_bit()?;
    if vcl_hrd == 1 {
        r.skip_hrd_parameters()?;
    }
    if nal_hrd == 1 || vcl_hrd == 1 {
        r.read_bit()?; // low_delay_hrd_flag
    }
    r.read_bit()?; // pic_struct_present_flag
    if r.read_bit()? == 0 {
        return None; // bitstream_restriction_flag == 0
    }

    r.read_bit()?; // motion_vectors_over_pic_boundaries_flag
    r.read_ue()?; // max_bytes_per_pic_denom
    r.read_ue()?; // max_bits_per_mb_denom
    r.read_ue()?; // log2_max_mv_length_horizontal
    r.read_ue()?; // log2_max_mv_length_vertical
    let max_num_reorder_frames = r.read_ue()?;
    let buf_start = r.bit_pos;
    let max_dec_frame_buffering = r.read_ue()?;
    let buf_end = r.bit_pos;

    if max_num_reorder_frames != 0 || max_dec_frame_buffering <= max_num_ref_frames {
        return None;
    }

    // Locate the RBSP trailing stop bit (the last `1` bit in `rbsp`) so padding zeros are preserved cleanly.
    let mut stop_bit_pos = None;
    for p in (buf_end..r.total_bits()).rev() {
        if ((rbsp[p / 8] >> (7 - (p % 8))) & 1) == 1 {
            stop_bit_pos = Some(p);
            break;
        }
    }
    let stop_bit_pos = stop_bit_pos?;

    let mut out_bits = Vec::with_capacity(r.total_bits() + 8);
    push_bits(&mut out_bits, &rbsp, 0, buf_start);
    push_ue(&mut out_bits, max_num_ref_frames);
    push_bits(&mut out_bits, &rbsp, buf_end, stop_bit_pos + 1);
    while !out_bits.len().is_multiple_of(8) {
        out_bits.push(0);
    }
    let new_rbsp = pack_bits_to_rbsp(&out_bits);

    let mut out_nalu = Vec::with_capacity(sps_nalu.len() + 4);
    out_nalu.push(sps_nalu[0]);
    write_annexb_escaped(&new_rbsp, 0, &mut out_nalu);
    Some(out_nalu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_vaapi_sps_max_dec_frame_buffering_to_match_chromium_vui_rewriter() {
        // Real AMD Renoir `vah264enc` SPS (`max_num_ref_frames=1, max_num_reorder_frames=0,
        // max_dec_frame_buffering=2`) and the exact Chromium `SpsVuiRewriter` output (`0x37 -> 0x35`).
        let vaapi_sps: [u8; 28] = [
            0x27, 0x42, 0xc0, 0x16, 0xab, 0x40, 0x50, 0x17, 0xfc, 0xbf, 0xf8, 0x00, 0x08, 0x00,
            0x08, 0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x14, 0x4f, 0x84, 0x42, 0x37,
        ];
        let expected_chromium_sps: [u8; 28] = [
            0x27, 0x42, 0xc0, 0x16, 0xab, 0x40, 0x50, 0x17, 0xfc, 0xbf, 0xf8, 0x00, 0x08, 0x00,
            0x08, 0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x14, 0x4f, 0x84, 0x42, 0x35,
        ];

        let rewritten = normalize_h264_sps_vui_for_webrtc(&vaapi_sps)
            .expect("VA-API SPS with max_dec_frame_buffering=2 must be normalized");
        assert_eq!(rewritten.as_slice(), expected_chromium_sps.as_slice());

        // Already-normalized Chromium SPS must be a no-op (`None`).
        assert_eq!(
            normalize_h264_sps_vui_for_webrtc(&expected_chromium_sps),
            None
        );

        // Truncated/garbage inputs must never panic.
        assert_eq!(normalize_h264_sps_vui_for_webrtc(&[]), None);
        assert_eq!(normalize_h264_sps_vui_for_webrtc(&[0x67, 0x42, 0xE0]), None);
        assert_eq!(
            normalize_h264_sps_vui_for_webrtc(&[0x68, 0xCE, 0x3C, 0x80]),
            None
        );
    }
}
